//! Turns from agy's two signal streams: the pane's status records and kitchen's own hooks. A turn
//! opens on agy's first `PreInvocation` or its `working` record, and closes exactly once: on
//! `Stop`, on an `idle` with no `done` (Esc), or, after `done`, when kitchen gives up waiting for
//! `Stop` and the user unpauses the cook.
use crate::session::{Events, Lifecycle};
use crate::state::{Agent, short};
use crate::tap::{Kind, ProgramStatus, State};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

/// How long kitchen waits for `Stop` after agy reports `done`, or for `done` after `Stop`.
pub const STOP_WAIT: u64 = 10;
/// How long an interrupted turn waits for its own `PreInvocation`, which says whose turn it was.
const INPUT_WAIT: u64 = 2;
const TRANSCRIPT_LIMIT: u64 = 4 * 1024 * 1024;

/// What kitchen has read of one agy cook, saved with the agent.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Track {
    /// The pane whose tap the offset belongs to; records count only from the current pane.
    pub pane: String,
    pub offset: u64,
    /// Records read so far, which numbers the approvals agy asks for.
    pub records: u64,
    /// Whether the last record was idle or done.
    pub idle: bool,
    /// The last spooled hook consumed.
    pub spool: Option<String>,
    /// The conversation the cook's first ticket ran in; hooks from any other don't count.
    pub conversation: Option<String>,
    pub turn: Option<Turn>,
    /// A turn ended before its PreInvocation arrived, so the next one is that turn's.
    #[serde(default)]
    pub late: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Turn {
    pub id: String,
    /// agy reported the turn working; status records before that belong to the turn before.
    pub working: bool,
    /// The first line of the turn's user input: `Kitchen ticket <id>` for a ticket.
    pub line: Option<String>,
    pub transcript: Option<PathBuf>,
    /// agy's `done` or `error` message, once it reports the turn finished.
    pub done: Option<String>,
    pub error: Option<String>,
    /// The error agy's `Stop` hook gave, empty for none, once it arrived.
    pub stop: Option<String>,
    /// When `done` or `Stop` arrived, in seconds, while the other is still awaited.
    pub finishing: Option<u64>,
    /// When an idle interrupted the turn before its `PreInvocation` arrived.
    pub ended: Option<u64>,
    /// The cook is paused waiting for `Stop`.
    pub held: bool,
    /// The approval agy is waiting for: its id and text.
    pub blocked: Option<(String, String)>,
}

/// Facts from one cook's new records and hooks.
pub struct Signals<'a> {
    pub track: Track,
    pub events: Events<'static>,
    /// How many of the hooks given to `batch` it consumed; the rest belong to a later turn.
    pub used: usize,
    agent: &'a Agent,
    /// The active ticket, until a turn closes without acknowledging it.
    active: Option<String>,
    /// `~/.gemini/antigravity-cli`, where agy keeps transcripts.
    cli: PathBuf,
    /// The cook's kitchen hooks file, for the missing-Stop notice.
    hooks: PathBuf,
}

impl<'a> Signals<'a> {
    pub fn new(agent: &'a Agent, track: Track, cli: PathBuf, hooks: PathBuf) -> Self {
        Signals {
            track,
            events: Vec::new(),
            used: 0,
            agent,
            active: agent
                .active
                .clone()
                .filter(|_| agent.ticket_prompt.is_none()),
            cli,
            hooks,
        }
    }
    fn emit(&mut self, fact: Lifecycle<'static>) {
        self.events.push((self.agent.name.clone(), fact));
    }
    fn open(&mut self) -> &mut Turn {
        self.track.turn.get_or_insert_with(|| Turn {
            id: uuid::Uuid::new_v4().to_string(),
            ..Turn::default()
        })
    }
    fn resolve(&mut self) {
        if let Some((id, _)) = self.track.turn.as_mut().and_then(|t| t.blocked.take()) {
            self.emit(Lifecycle::RequestResolved(id));
        }
    }
    /// Applies one observation: the tap's records and the spooled hooks, each in its own order.
    /// A hook joins the turn its records belong to, because agy may spool a turn's
    /// `PreInvocation` after the turn's `working` or even its `idle`, and its `Stop` before its
    /// `done` or `error`.
    pub fn batch(&mut self, records: &[ProgramStatus], hooks: &[Value], now: u64) {
        for r in records {
            self.join(hooks, now);
            self.record(r, now);
        }
        self.join(hooks, now);
    }
    fn record(&mut self, r: &ProgramStatus, now: u64) {
        self.track.records += 1;
        self.track.idle = matches!(r.state, State::Idle | State::Done);
        let records = self.track.records;
        // The next turn's start ends a turn still waiting for its PreInvocation, or for the
        // Stop or terminal record it is missing. A Stop alone may be joined before its own
        // turn's later records, so it counts only once the turn is held.
        if let Some(turn) = self
            .track
            .turn
            .as_ref()
            .filter(|_| r.state == State::Working)
        {
            if turn.ended.is_some() {
                self.expire();
            } else if turn.working && (turn.done.is_some() || turn.held) {
                self.finish();
            }
        }
        let Some(turn) = &mut self.track.turn else {
            if r.state == State::Working {
                let turn = self.open();
                turn.working = true;
                let prompt = turn.id.clone();
                self.emit(Lifecycle::Accepted {
                    prompt,
                    ticket: None,
                });
            }
            return;
        };
        if r.state == State::Working {
            turn.working = true;
            return self.resolve();
        }
        if !turn.working {
            return;
        }
        match r.state {
            State::Blocked => {
                let id = format!("{}:{records}", turn.id);
                let text: String = match (r.kind, &r.msg) {
                    (Some(Kind::Auth), _) => signed_out(&self.agent.name),
                    (Some(Kind::Question), Some(msg)) => format!("agy is asking a question: {msg}"),
                    (_, Some(msg)) => format!("agy is waiting for approval: {msg}"),
                    _ => "agy is waiting for input".into(),
                };
                turn.blocked = Some((id.clone(), text.clone()));
                self.emit(Lifecycle::Approval { id, text });
            }
            State::Done | State::Error => {
                if r.state == State::Error {
                    turn.error = r.msg.clone().or(Some(String::new()));
                }
                turn.done = Some(r.msg.clone().unwrap_or_default());
                turn.finishing.get_or_insert(now);
                let stopped = turn.stop.is_some();
                self.resolve();
                if stopped {
                    self.finish();
                }
            }
            // After Stop, the turn still waits for agy's done or error.
            State::Idle if turn.done.is_some() || turn.stop.is_some() => {}
            // An idle with no done and no Stop: the turn was interrupted, once its own
            // PreInvocation says whose turn it was.
            State::Idle if turn.line.is_none() => _ = turn.ended.get_or_insert(now),
            State::Idle => self.interrupt(),
            State::Working => unreachable!(),
        }
    }
    /// Consumes the hooks up to the first `PreInvocation` of a turn after the open one. A hook
    /// counts only from the cook's conversation, and before that is known only the active
    /// ticket's own `PreInvocation` counts, which binds it. A `Stop` counts only for the open
    /// turn's input.
    fn join(&mut self, hooks: &[Value], now: u64) {
        while let Some(payload) = hooks.get(self.used) {
            let line = payload["lastUserInput"]
                .as_str()
                .and_then(|input| input.lines().next())
                .map(String::from);
            let conversation = payload["conversationId"].as_str();
            let event = payload["hookEventName"].as_str();
            let opens = event == Some("PreInvocation") && payload["invocationNum"] == 0;
            let owned = match &self.track.conversation {
                Some(c) => conversation == Some(c.as_str()),
                None => {
                    opens
                        && conversation.is_some()
                        && self.active.as_deref().is_some_and(|active| {
                            line.as_deref().and_then(marker).as_deref() == Some(short(active))
                        })
                }
            };
            let open = self.track.turn.as_ref().map(|t| t.line.clone());
            if owned && opens && open.as_ref().is_some_and(Option::is_some) {
                return;
            }
            self.used += 1;
            let transcript = conversation.and_then(|c| owned_transcript(&self.cli, c, payload));
            let ticket = line.as_deref().and_then(marker);
            match event {
                _ if !owned => {}
                _ if opens
                    && std::mem::take(&mut self.track.late)
                    && self
                        .active
                        .as_deref()
                        .is_none_or(|active| ticket.as_deref() != Some(short(active))) => {}
                _ if opens => {
                    self.track.conversation = conversation.map(String::from);
                    let turn = self.open();
                    turn.line = line;
                    turn.transcript = transcript;
                    let (prompt, ticket) = (turn.id.clone(), turn.line.as_deref().and_then(marker));
                    let blocked = turn.blocked.clone();
                    self.emit(Lifecycle::Accepted { prompt, ticket });
                    // Acceptance clears the cook's block, so one agy already reported stays.
                    if let Some((id, text)) = blocked {
                        self.emit(Lifecycle::Approval { id, text });
                    }
                    if self.track.turn.as_ref().is_some_and(|t| t.ended.is_some()) {
                        self.interrupt();
                    }
                }
                Some("Stop") if line.is_some() && open.as_ref() == Some(&line) => {
                    let turn = self.track.turn.as_mut().unwrap();
                    turn.transcript = transcript.or(turn.transcript.take());
                    turn.stop = Some(payload["error"].as_str().unwrap_or_default().into());
                    turn.finishing.get_or_insert(now);
                    if turn.done.is_some() {
                        self.finish();
                    }
                }
                _ => {}
            }
        }
    }
    /// Waits `STOP_WAIT` for `Stop` after `done`, then holds the queue until the user unpauses
    /// the cook, and then reports the turn from its transcript.
    pub fn tick(&mut self, now: u64) {
        let agent = self.agent;
        let Some(turn) = &mut self.track.turn else {
            return;
        };
        if turn.ended.is_some_and(|since| now >= since + INPUT_WAIT) {
            return self.expire();
        }
        if turn.held && agent.paused.is_none() {
            return self.finish();
        }
        if turn.held || turn.finishing.is_none_or(|since| now < since + STOP_WAIT) {
            return;
        }
        turn.held = true;
        let ticket = turn
            .line
            .as_deref()
            .and_then(marker)
            .unwrap_or_else(|| "the current turn".into());
        let (name, execution) = (&agent.name, &agent.execution);
        let then = format!(
            "Then run kitchen unpause {name} to report the ticket from the transcript and continue, or kitchen clock-out {name}."
        );
        let text = if turn.done.is_some() {
            format!(
                "agy reported done for ticket {ticket}, but its Stop hook didn't arrive within {STOP_WAIT} s, so kitchen is holding {name}'s queue. Check kitchen peek {name} and {}. {then}",
                self.hooks.display()
            )
        } else {
            format!(
                "agy's Stop hook arrived for ticket {ticket}, but agy didn't report the turn done or failed within {STOP_WAIT} s, so kitchen is holding {name}'s queue. Check kitchen peek {name}. {then}"
            )
        };
        let key = format!("{execution}:stop:{}", turn.id);
        self.emit(Lifecycle::Notice {
            key,
            text,
            outcome: "blocked",
        });
    }
    /// Interrupts a turn whose PreInvocation never came; it may still arrive.
    fn expire(&mut self) {
        self.track.late = true;
        self.interrupt();
    }
    fn interrupt(&mut self) {
        self.close(
            "interrupted",
            "agy's turn was interrupted before the cook reported. It may have left partial work, such as edits or commits: check its folder or kitchen peek it. If you didn't interrupt it, ask the head chef before ticketing the work again.".into(),
        );
    }
    /// Closes a turn agy finished: failed with agy's own message if either signal says so.
    fn finish(&mut self) {
        let turn = self.track.turn.as_ref().unwrap();
        let osc = turn.error.clone().filter(|e| !e.is_empty());
        let stop = turn.stop.clone().filter(|e| !e.is_empty());
        if turn.error.is_some() || stop.is_some() {
            let text = osc.or(stop).unwrap_or_else(|| "agy's turn failed".into());
            self.close("failed", text);
        } else {
            let text = self.reply();
            self.close("completed", text);
        }
    }
    /// The turn's reply: from its transcript, else agy's `done` message.
    fn reply(&self) -> String {
        let turn = self.track.turn.as_ref().unwrap();
        turn.transcript
            .as_deref()
            .zip(turn.line.as_deref())
            .and_then(|(path, line)| reply(path, line))
            .or_else(|| turn.done.clone().filter(|d| !d.is_empty()))
            .unwrap_or_else(|| format!("agy finished the turn, but kitchen found no reply in its transcript or status. Check kitchen peek {} and the cook's work before treating the ticket as done.", self.agent.name))
    }
    fn close(&mut self, outcome: &'static str, text: String) {
        let turn = self.track.turn.take().unwrap();
        let ticket = turn.line.as_deref().and_then(marker);
        self.emit(Lifecycle::TurnFinished {
            id: turn.id,
            outcome: outcome.into(),
            silent: text == "SILENT",
            text,
        });
        // A failed turn leaves agy ready for the next ticket, and a late Stop lifts the hold.
        if outcome == "failed" || turn.held {
            self.emit(Lifecycle::Unpaused);
        }
        if let Some(active) = self.active.take()
            && ticket.as_deref() != Some(short(&active))
        {
            let text = unacknowledged(&self.agent.name);
            self.emit(Lifecycle::Reported {
                ticket: active,
                text,
                outcome: "interrupted",
            });
        }
    }
}

pub fn signed_out(name: &str) -> String {
    format!(
        "agy is signed out. Ask the head chef to sign in from kitchen attach {name}, then kitchen unpause {name}."
    )
}

pub fn unacknowledged(name: &str) -> String {
    format!(
        "agy didn't confirm it took this ticket, so kitchen marked it interrupted and won't resend it. agy may still run it: check kitchen peek {name} before ticketing the work again."
    )
}

/// The ticket a turn's first line names.
fn marker(line: &str) -> Option<String> {
    line.strip_prefix("Kitchen ticket ").map(String::from)
}

/// The hook's transcript, if it is exactly agy's transcript for `conversation`, a single path
/// component.
fn owned_transcript(cli: &Path, conversation: &str, payload: &Value) -> Option<PathBuf> {
    let mut parts = Path::new(conversation).components();
    if !matches!(
        (parts.next(), parts.next()),
        (Some(std::path::Component::Normal(_)), None)
    ) {
        return None;
    }
    // Resolved, the path must still be exactly this one: no link on the way leads elsewhere.
    let expected = fs::canonicalize(cli.join("brain"))
        .ok()?
        .join(conversation)
        .join(".system_generated/logs/transcript_full.jsonl");
    let given = fs::canonicalize(payload["transcriptPath"].as_str()?).ok()?;
    (expected == given).then_some(given)
}

/// The path an open file actually has, whatever links led to it.
fn opened_path(file: &fs::File) -> Option<PathBuf> {
    use std::os::fd::AsRawFd;
    #[cfg(target_os = "macos")]
    {
        let mut buf = vec![0u8; libc::PATH_MAX as usize];
        // SAFETY: F_GETPATH writes at most PATH_MAX bytes, NUL-terminated, into `buf`.
        if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETPATH, buf.as_mut_ptr()) } == -1 {
            return None;
        }
        let path = std::ffi::CStr::from_bytes_until_nul(&buf).ok()?;
        use std::os::unix::ffi::OsStrExt;
        Some(PathBuf::from(std::ffi::OsStr::from_bytes(path.to_bytes())))
    }
    #[cfg(not(target_os = "macos"))]
    fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd())).ok()
}

/// The final reply to the turn whose input starts with `line`: the last done planner response
/// after the last matching user input, and before the next user input. Reads at most the
/// transcript's last 4 MiB, and only from the resolved `path` itself, not through a link.
pub fn reply(path: &Path, line: &str) -> Option<String> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)
        .ok()?;
    if opened_path(&file)? != path {
        return None;
    }
    let meta = file.metadata().ok().filter(|m| m.is_file())?;
    let start = meta.len().saturating_sub(TRANSCRIPT_LIMIT);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = Vec::new();
    file.take(TRANSCRIPT_LIMIT).read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    // Past the limit, the first line may be cut.
    let steps: Vec<Value> = text
        .lines()
        .skip(usize::from(start > 0))
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    let input = |s: &Value| s["type"] == "USER_INPUT";
    let first = steps.iter().rposition(|s| {
        input(s)
            && s["content"]
                .as_str()
                .and_then(|c| c.split_once("<USER_REQUEST>\n"))
                .is_some_and(|(_, request)| request.lines().next() == Some(line))
    })?;
    steps[first + 1..]
        .iter()
        .take_while(|s| !input(s))
        .filter(|s| s["type"] == "PLANNER_RESPONSE" && s["status"] == "DONE")
        .filter_map(|s| s["content"].as_str().filter(|c| !c.is_empty()))
        .last()
        .map(String::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TRANSCRIPT: &str = include_str!("../../tests/agy-1.5.14/transcript_full.jsonl");

    #[test]
    fn the_reply_is_bound_to_the_tickets_own_turn() {
        let dir = tempfile::tempdir().unwrap();
        let path = fs::canonicalize(dir.path())
            .unwrap()
            .join("transcript_full.jsonl");
        fs::write(&path, TRANSCRIPT).unwrap();
        let reply = |line: &str| reply(&path, line);
        assert!(
            reply("Kitchen ticket a1a1a1a1")
                .unwrap()
                .starts_with("The `viaadddir` echo tool returned:")
        );
        // Every planner response of this turn failed, so it has no reply; a later turn's is not used.
        assert_eq!(reply("Kitchen ticket a2a2a2a2"), None);
        assert_eq!(reply("Kitchen ticket a3a3a3a3").as_deref(), Some("A1"));
        assert_eq!(reply("Kitchen ticket ffffffff"), None);
        // Only the transcript's last 4 MiB is read.
        let filler = format!(
            "{}\n",
            serde_json::json!({"type":"GENERIC","status":"DONE","content":"x".repeat(1024)})
        );
        fs::write(&path, format!("{TRANSCRIPT}{}", filler.repeat(4 * 1024))).unwrap();
        assert_eq!(reply("Kitchen ticket a3a3a3a3"), None);
        fs::write(&path, format!("{}{TRANSCRIPT}", filler.repeat(4 * 1024))).unwrap();
        assert_eq!(reply("Kitchen ticket a3a3a3a3").as_deref(), Some("A1"));
    }

    #[test]
    fn only_agys_own_transcript_for_the_conversation_counts() {
        let dir = tempfile::tempdir().unwrap();
        let cli = fs::canonicalize(dir.path()).unwrap();
        let logs = cli.join("brain/c1/.system_generated/logs");
        fs::create_dir_all(&logs).unwrap();
        fs::write(logs.join("transcript_full.jsonl"), TRANSCRIPT).unwrap();
        fs::write(cli.join("other.jsonl"), TRANSCRIPT).unwrap();
        let hook = |path: &Path| serde_json::json!({ "transcriptPath": path });
        let own = logs.join("transcript_full.jsonl");
        assert_eq!(owned_transcript(&cli, "c1", &hook(&own)), Some(own.clone()));
        assert_eq!(owned_transcript(&cli, "c2", &hook(&own)), None);
        assert_eq!(
            owned_transcript(&cli, "c1", &hook(&cli.join("other.jsonl"))),
            None
        );
        // A link at the transcript's path, or at the conversation's folder, leads outside.
        let link = cli.join("brain/c2/.system_generated/logs/transcript_full.jsonl");
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(cli.join("other.jsonl"), &link).unwrap();
        std::os::unix::fs::symlink(cli.join("brain/c1"), cli.join("brain/c3")).unwrap();
        let c3 = cli.join("brain/c3/.system_generated/logs/transcript_full.jsonl");
        assert_eq!(owned_transcript(&cli, "c2", &hook(&link)), None);
        assert_eq!(owned_transcript(&cli, "c3", &hook(&c3)), None);
        // A transcript swapped for a link after it was checked isn't read.
        fs::rename(&own, cli.join("own.jsonl")).unwrap();
        std::os::unix::fs::symlink(cli.join("own.jsonl"), &own).unwrap();
        assert_eq!(reply(&own, "Kitchen ticket a3a3a3a3"), None);
    }
}

#[cfg(test)]
mod order {
    use super::*;

    /// Runs `steps` through one cook's tracker and returns the facts, applying them to the agent
    /// as the supervisor would. Steps are `;`-separated observations of `seconds records |
    /// hooks`. A hook is `event:input[@conversation][!error]`, where input `A` is ticket
    /// a1a1a1a1; `unpause` as a record unpauses the cook.
    fn run(steps: &str) -> String {
        let mut agent: Agent = serde_json::from_value(serde_json::json!({"name":"gem","role":"eng","cwd":"/","execution":"e1","backend":"agy","handle":"Starting","socket":null,"ready":true,"busy":true,"active":"a1a1a1a1-0000"})).unwrap();
        let (mut track, mut facts) = (Track::default(), Vec::new());
        for step in steps.split(';') {
            let (records, hooks) = step.split_once('|').unwrap_or((step, ""));
            let mut records = records.split_whitespace();
            let now = records.next().unwrap().parse().unwrap();
            let records: Vec<_> = records
                .filter(|r| *r != "unpause" || agent.paused.take().is_none())
                .map(|r| {
                    let r = match r.split_once(":msg=") {
                        Some((h, m)) => format!("state={h}:app=antigravity:msg={m}"),
                        None => format!("state={r}:app=antigravity"),
                    };
                    crate::tap::parse(&r).unwrap()
                })
                .collect();
            let hooks: Vec<_> = hooks
                .split_whitespace()
                .map(|h| {
                    let (h, error) = h.split_once('!').unwrap_or((h, ""));
                    let (h, conversation) = h.split_once('@').unwrap_or((h, "c1"));
                    let (event, input) = h.split_once(':').unwrap();
                    let input = if input == "A" { "Kitchen ticket a1a1a1a1\nwork" } else { input };
                    let event = if event == "pre" { "PreInvocation" } else { "Stop" };
                    serde_json::json!({"hookEventName":event,"conversationId":conversation,"invocationNum":0,"lastUserInput":input,"error":error})
                })
                .collect();
            let mut signals =
                Signals::new(&agent, track, "/nonexistent".into(), "hooks.json".into());
            signals.batch(&records, &hooks, now);
            signals.tick(now);
            if signals.used < hooks.len() {
                facts.push(format!("kept {}", hooks.len() - signals.used));
            }
            track = signals.track;
            for (_, fact) in signals.events {
                facts.push(match fact {
                    Lifecycle::Accepted { prompt, ticket } => {
                        if ticket.is_some() {
                            agent.ticket_prompt = Some(prompt);
                        }
                        format!("accepted {}", ticket.as_deref().unwrap_or("-"))
                    }
                    Lifecycle::TurnFinished {
                        outcome,
                        text,
                        silent,
                        ..
                    } => {
                        agent.active = agent
                            .active
                            .take()
                            .filter(|_| agent.ticket_prompt.take().is_none());
                        let silent = if silent { " silent" } else { "" };
                        format!(
                            "{outcome}{silent}: {}",
                            text.split(['.', ' ']).next().unwrap()
                        )
                    }
                    Lifecycle::Reported { .. } => {
                        agent.active = None;
                        "unacknowledged".into()
                    }
                    Lifecycle::Notice { text, .. } => {
                        agent.paused = Some(text);
                        "held".into()
                    }
                    Lifecycle::Unpaused => "unpaused".into(),
                    _ => "other".into(),
                });
            }
        }
        facts.join(", ")
    }

    #[test]
    fn turns_close_once_whatever_order_records_and_hooks_arrive_in() {
        for row in [
            // One batch, Stop before done, or Stop within the wait: the ticket completes.
            "0 working done:msg=VGhl idle | pre:A stop:A => accepted a1a1a1a1, completed: The",
            "0 working | pre:A; 0 | stop:A; 0 done:msg=VGhl idle => accepted a1a1a1a1, completed: The",
            "0 working done:msg=VGhl idle | pre:A; 9 | stop:A => accepted a1a1a1a1, completed: The",
            // No Stop within the wait holds the cook; unpausing, or a late Stop, reports it.
            "0 working done:msg=VGhl idle | pre:A; 10; 11 unpause => accepted a1a1a1a1, held, completed: The, unpaused",
            "0 working done:msg=VGhl idle | pre:A; 10; 11 | stop:A => accepted a1a1a1a1, held, completed: The, unpaused",
            // A PreInvocation spooled after its turn's working and idle: delivered, then Esc.
            "0 working idle | pre:A => accepted a1a1a1a1, interrupted: agy's",
            // ...or in a later observation, within the grace for it.
            "0 working idle; 1 | pre:A => accepted -, accepted a1a1a1a1, interrupted: agy's",
            // The grace runs from the first idle; a PreInvocation after it doesn't reopen.
            "0 working idle; 1 idle; 2; 3 | pre:A => accepted -, interrupted: agy's, unacknowledged",
            "0 working done:msg=VGhl idle | pre:A stop:A; 1 working idle; 3; 4 | pre:hi; 5 working done:msg=VGhl idle | pre:hi2 stop:hi2 => accepted a1a1a1a1, completed: The, accepted -, interrupted: agy's, accepted -, completed: The",
            // agy's error is kept whether Stop comes after it, before it, or not at all.
            "0 working error:msg=Ym9vbQ== | pre:A; 1 | stop:A!executor => accepted a1a1a1a1, failed: boom, unpaused",
            "0 working | pre:A; 0 | stop:A!executor; 1 error:msg=Ym9vbQ== idle => accepted a1a1a1a1, failed: boom, unpaused",
            "0 working error:msg=Ym9vbQ== idle | pre:A; 10; 11 unpause => accepted a1a1a1a1, held, failed: boom, unpaused",
            // A Stop for other input, or from another conversation, doesn't close the turn.
            "0 working done:msg=VGhl idle | pre:A stop:Z stop:A@c2; 10 => accepted a1a1a1a1, held",
            // Only the ticket's own PreInvocation binds the conversation, so a manual turn's
            // hooks don't count before it.
            "0 working done idle | pre:hello stop:hello; 10 => accepted -, held",
            // Two turns in one batch: a stale idle doesn't close the second before its working.
            "0 working done:msg=VGhl idle working idle | pre:A stop:A pre:hi => accepted a1a1a1a1, completed: The, accepted -, interrupted: agy's",
            // A later turn's PreInvocation waits in the spool for the open turn's records.
            "0 | pre:A stop:A pre:hi; 0 working done:msg=VGhl idle working => kept 1, accepted a1a1a1a1, completed: The, accepted -",
            // A reply of exactly SILENT is saved without notifying anyone.
            "0 working done:msg=U0lMRU5U idle | pre:A stop:A => accepted a1a1a1a1, completed silent: SILENT",
            // A turn with no ticket marker leaves the ticket unacknowledged.
            "0 working idle; 1; 2 => accepted -, interrupted: agy's, unacknowledged",
            // A Stop with no done or error waits for one, keeps an error that follows, and holds
            // the cook if none comes.
            "0 working | pre:A stop:A; 0 idle; 1 error:msg=Ym9vbQ== => accepted a1a1a1a1, failed: boom, unpaused",
            "0 working | pre:A stop:A!executor; 10; 11 unpause => accepted a1a1a1a1, held, failed: executor, unpaused",
            "0 working | pre:A stop:A; 10; 11 unpause => accepted a1a1a1a1, held, completed: agy, unpaused",
            // A later turn ends the held one, and its reply stays its own.
            "0 working | pre:A stop:A; 10; 11 working done:msg=bWFudWFs idle => accepted a1a1a1a1, held, completed: agy, unpaused, accepted -",
            "0 working done:msg=VGhl idle | pre:A; 1 working done:msg=bWFudWFs idle => accepted a1a1a1a1, completed: The, accepted -",
        ] {
            let (steps, want) = row.split_once(" => ").unwrap();
            assert_eq!(run(steps), want, "{steps}");
        }
    }

    #[test]
    fn with_no_active_ticket_nothing_binds_the_conversation() {
        let agent: Agent = serde_json::from_value(serde_json::json!({"name":"gem","role":"eng","cwd":"/","execution":"e1","backend":"agy","handle":"Starting","socket":null,"ready":true,"busy":false})).unwrap();
        let mut signals = Signals::new(&agent, Track::default(), "/x".into(), "/x".into());
        let hook = serde_json::json!({"hookEventName":"PreInvocation","conversationId":"c9","invocationNum":0,"lastUserInput":"hello"});
        signals.batch(&[], &[hook], 0);
        assert_eq!(signals.track.conversation, None);
    }

    #[test]
    fn agys_own_hook_payloads_close_a_turn_in_the_bound_conversation() {
        let agent: Agent = serde_json::from_value(serde_json::json!({"name":"gem","role":"eng","cwd":"/","execution":"e1","backend":"agy","handle":"Starting","socket":null,"ready":true,"busy":false})).unwrap();
        let hooks: Vec<Value> = include_str!("../../tests/agy-1.5.14/hooks.jsonl")
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let track = Track {
            conversation: hooks[0]["conversationId"].as_str().map(String::from),
            ..Track::default()
        };
        let mut signals =
            Signals::new(&agent, track, PathBuf::from("/nonexistent"), PathBuf::new());
        let records = ["working", "done", "idle"]
            .map(|r| crate::tap::parse(&format!("state={r}:app=antigravity")).unwrap());
        signals.batch(&records, &hooks, 0);
        assert_eq!(signals.used, 2);
        assert!(signals.track.turn.is_none());
        assert!(
            matches!(&signals.events[..], [(_, Lifecycle::Accepted { .. }), (_, Lifecycle::TurnFinished { outcome, .. })] if outcome == "completed")
        );
    }
}
