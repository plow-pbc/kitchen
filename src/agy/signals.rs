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

/// How long kitchen waits for `Stop` after agy reports `done`.
pub const STOP_WAIT: u64 = 10;
const TRANSCRIPT_LIMIT: u64 = 4 * 1024 * 1024;

/// What kitchen has read of one agy cook, saved with the agent.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Track {
    /// The pane whose tap the offset belongs to; records count only from the current pane.
    pub pane: String,
    pub offset: u64,
    /// Records read so far, which orders a record against a turn's opening.
    pub records: u64,
    /// Whether the last record was idle or done.
    pub idle: bool,
    /// The last spooled hook consumed.
    pub spool: Option<String>,
    pub turn: Option<Turn>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Turn {
    pub id: String,
    pub opened: u64,
    /// The first line of the turn's user input: `Kitchen ticket <id>` for a ticket.
    pub line: Option<String>,
    pub conversation: Option<String>,
    pub transcript: Option<PathBuf>,
    /// agy's `done` or `error` message, once it reports the turn finished.
    pub done: Option<String>,
    pub error: Option<String>,
    /// When `done` arrived, in seconds, while `Stop` is still awaited.
    pub finishing: Option<u64>,
    /// The cook is paused waiting for `Stop`.
    pub held: bool,
    /// The approval agy is waiting for: its id and text.
    pub blocked: Option<(String, String)>,
}

/// Facts from one cook's new records and hooks.
pub struct Signals<'a> {
    pub track: Track,
    pub events: Events<'static>,
    agent: &'a Agent,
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
            agent,
            cli,
            hooks,
        }
    }
    fn emit(&mut self, fact: Lifecycle<'static>) {
        self.events.push((self.agent.name.clone(), fact));
    }
    fn open(&mut self) -> &mut Turn {
        let opened = self.track.records;
        self.track.turn.get_or_insert_with(|| Turn {
            id: uuid::Uuid::new_v4().to_string(),
            opened,
            ..Turn::default()
        })
    }
    fn resolve(&mut self) {
        if let Some((id, _)) = self.track.turn.as_mut().and_then(|t| t.blocked.take()) {
            self.emit(Lifecycle::RequestResolved(id));
        }
    }
    pub fn record(&mut self, r: &ProgramStatus, now: u64) {
        self.track.records += 1;
        self.track.idle = matches!(r.state, State::Idle | State::Done);
        let records = self.track.records;
        let Some(turn) = &mut self.track.turn else {
            if r.state == State::Working {
                let prompt = self.open().id.clone();
                self.emit(Lifecycle::Accepted {
                    prompt,
                    ticket: None,
                });
            }
            return;
        };
        match r.state {
            State::Working => self.resolve(),
            State::Blocked => {
                let id = format!("{}:{records}", turn.id);
                let text: String = match (r.kind, &r.msg) {
                    (Some(Kind::Auth), _) => format!("agy is signed out. Ask the head chef to sign in from kitchen attach {0}, then kitchen unpause {0}.", self.agent.name),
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
                self.resolve();
            }
            // An idle after the opening with no done before it: the turn was interrupted.
            State::Idle if turn.done.is_none() && records > turn.opened => self.close(
                "interrupted",
                "agy's turn was interrupted before the cook reported. It may have left partial work, such as edits or commits: check its folder or kitchen peek it. If you didn't interrupt it, ask the head chef before ticketing the work again.".into(),
            ),
            State::Idle => {}
        }
    }
    pub fn hook(&mut self, payload: &Value) {
        let conversation = payload["conversationId"].as_str().map(String::from);
        if self
            .track
            .turn
            .as_ref()
            .is_some_and(|t| t.conversation.is_some() && t.conversation != conversation)
        {
            return;
        }
        match payload["hookEventName"].as_str() {
            Some("PreInvocation") if payload["invocationNum"] == 0 => {
                let line = payload["lastUserInput"]
                    .as_str()
                    .and_then(|input| input.lines().next())
                    .map(String::from);
                let transcript = conversation
                    .as_deref()
                    .and_then(|c| owned_transcript(&self.cli, c, payload));
                let turn = self.open();
                turn.line = line;
                turn.conversation = conversation;
                turn.transcript = transcript;
                let (prompt, ticket) = (turn.id.clone(), turn.line.as_deref().and_then(marker));
                let blocked = turn.blocked.clone();
                self.emit(Lifecycle::Accepted { prompt, ticket });
                // Acceptance clears the cook's block, so one agy already reported stays.
                if let Some((id, text)) = blocked {
                    self.emit(Lifecycle::Approval { id, text });
                }
            }
            Some("Stop") if self.track.turn.is_some() => {
                if let Some(path) = conversation
                    .as_deref()
                    .and_then(|c| owned_transcript(&self.cli, c, payload))
                {
                    self.track.turn.as_mut().unwrap().transcript = Some(path);
                }
                let turn = self.track.turn.as_ref().unwrap();
                let error = payload["error"].as_str().filter(|e| !e.is_empty());
                let text = match (error, &turn.error) {
                    (None, None) => self.reply(),
                    (_, Some(osc)) if !osc.is_empty() => osc.clone(),
                    (e, _) => e.unwrap_or("agy's turn failed").to_owned(),
                };
                let outcome = if error.is_some() || turn.error.is_some() {
                    "failed"
                } else {
                    "completed"
                };
                self.close(outcome, text);
            }
            _ => {}
        }
    }
    /// Waits `STOP_WAIT` for `Stop` after `done`, then holds the queue until the user unpauses
    /// the cook, and then reports the turn from its transcript.
    pub fn tick(&mut self, now: u64) {
        let agent = self.agent;
        let Some(turn) = &mut self.track.turn else {
            return;
        };
        if turn.held && agent.paused.is_none() {
            let text = self.reply();
            return self.close("completed", text);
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
        let text = format!(
            "agy reported done for ticket {ticket}, but its Stop hook didn't arrive within {STOP_WAIT} s, so kitchen is holding {name}'s queue. Check kitchen peek {name} and {}. Then run kitchen unpause {name} to report the ticket from the transcript and continue, or kitchen clock-out {name}.",
            self.hooks.display()
        );
        let key = format!("{execution}:stop:{}", turn.id);
        self.emit(Lifecycle::Notice {
            key,
            text,
            outcome: "blocked",
        });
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
        let a = self.agent;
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
        if let Some(active) = &a.active
            && a.ticket_prompt.is_none()
            && ticket.as_deref() != Some(short(active))
        {
            self.emit(Lifecycle::Reported {
                ticket: active.clone(),
                text: unacknowledged(&a.name),
                outcome: "interrupted",
            });
        }
    }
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
    let expected = cli
        .join("brain")
        .join(conversation)
        .join(".system_generated/logs/transcript_full.jsonl");
    let given = fs::canonicalize(payload["transcriptPath"].as_str()?).ok()?;
    (fs::canonicalize(&expected).ok()? == given).then_some(given)
}

/// The final reply to the turn whose input starts with `line`: the last done planner response
/// after the last matching user input, and before the next user input. Reads at most the
/// transcript's last 4 MiB.
pub fn reply(path: &Path, line: &str) -> Option<String> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .ok()?;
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
        let path = dir.path().join("transcript_full.jsonl");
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
    }
}

#[cfg(test)]
mod hook_fixtures {
    use super::*;

    #[test]
    fn agys_own_hook_payloads_open_and_close_a_turn() {
        let agent: Agent = serde_json::from_value(serde_json::json!({"name":"gem","role":"eng","cwd":"/","execution":"e1","backend":"agy","handle":"Starting","socket":null,"ready":true,"busy":false})).unwrap();
        let mut signals = Signals::new(
            &agent,
            Track::default(),
            PathBuf::from("/nonexistent"),
            PathBuf::new(),
        );
        for line in include_str!("../../tests/agy-1.5.14/hooks.jsonl").lines() {
            signals.hook(&serde_json::from_str(line).unwrap());
        }
        let facts: Vec<_> = signals
            .events
            .iter()
            .map(|(_, f)| match f {
                Lifecycle::Accepted { ticket, .. } => format!("accepted {ticket:?}"),
                Lifecycle::TurnFinished { outcome, text, .. } => format!("{outcome}: {text}"),
                _ => "other".into(),
            })
            .collect();
        assert_eq!(
            facts,
            [
                "accepted None",
                "completed: agy finished the turn, but kitchen found no reply in its transcript or status. Check kitchen peek gem and the cook's work before treating the ticket as done."
            ]
        );
        assert!(signals.track.turn.is_none());
    }
}
