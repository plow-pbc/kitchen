use crate::board::{AskId, Board, Event};
use crate::session::Handle;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Agent {
    pub name: String,
    pub role: String,
    #[serde(default)]
    pub backend: crate::session::Backend,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    /// Resolved from settings at hire; an agent saved before settings existed resumes as `auto`.
    #[serde(default)]
    pub permissions: crate::settings::Permissions,
    /// The Rex block an agent running in a terminal of its own runs in, when it is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rex: Option<crate::rex::Place>,
    /// The sous launched with the board's instructions; fixed for the life of its process.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub board: bool,
    pub cwd: PathBuf,
    pub execution: String,
    pub handle: Handle,
    pub socket: Option<PathBuf>,
    pub ready: bool,
    #[serde(default)]
    pub startup_deadline: Option<u64>,
    #[serde(default)]
    pub blocked: Option<Blocked>,
    pub busy: bool,
    pub prompt: Option<String>,
    pub active: Option<String>,
    #[serde(default)]
    pub paused: Option<String>,
    #[serde(default)]
    pub ticket_prompt: Option<String>,
    #[serde(default)]
    pub session: Option<String>,
    #[serde(default)]
    pub last_observed_turn: Option<String>,
    /// The turn running when the sous released the cook; its reply becomes an untracked report.
    #[serde(default)]
    pub released: Option<String>,
    #[serde(default)]
    pub context: Option<crate::context::Usage>,
    #[serde(default)]
    pub transcript: Option<PathBuf>,
    /// Finished agy turns already reported, so a resumed cook reports only newer ones.
    #[serde(default)]
    pub reported_turns: Option<u64>,
    /// Written by the Python-kitchen migration guide on agents it brings over. An imported Codex
    /// cook is saved as `Starting` with no turn, which a native hire only is when its role turn
    /// was cut off, so the marker tells resume this conversation is already set up.
    #[serde(default)]
    pub imported: bool,
}
impl Agent {
    /// The lifecycle label shown by `status` and `peek`; `alive` is the host's
    /// view of whether the session process is still running.
    pub fn state(&self, alive: bool) -> &'static str {
        if matches!(self.handle, Handle::Starting) {
            "starting"
        } else if !alive {
            "exited"
        } else if self.blocked.is_some() {
            "blocked"
        } else if self.paused.is_some() {
            "paused"
        } else if !self.ready {
            "starting"
        } else if self.busy {
            "busy"
        } else {
            "idle"
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Blocked {
    pub id: String,
    pub reason: String,
    pub since: u64,
    /// Always true: a block is reported when it starts. Version 2 readers require the field.
    pub reported: bool,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Ticket {
    pub id: String,
    pub cook: String,
    pub text: String,
    pub status: String,
    #[serde(default)]
    pub origin: Option<PathBuf>,
    #[serde(default)]
    pub reply_to: Option<String>,
    /// The board ask this ticket serves; none for unlinked tickets and with the board off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask: Option<AskId>,
    /// A message from the head chef to the sous, sent from the board.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub head_chef: bool,
    /// When the board saw it queued, from files saved before `queued_at`; folded into
    /// `queued_at` on load and never written.
    #[serde(default, rename = "created_at", skip_serializing)]
    pub board_queued_at: Option<u64>,
    /// Unix times, recorded only with the board on; older tickets have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<u64>,
    /// When the ticket was queued, unix seconds; absent on tickets saved before it was recorded.
    #[serde(default)]
    pub queued_at: Option<u64>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Report {
    pub id: String,
    pub cook: String,
    #[serde(default)]
    pub execution: Option<String>,
    pub ticket: Option<String>,
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub context: Option<crate::context::Usage>,
    pub text: String,
    pub outcome: String,
    pub acknowledged: bool,
    pub sent_to: Option<String>,
    /// When the board saw it arrive, from files saved before `received_at`; folded into
    /// `received_at` on load and never written.
    #[serde(default, rename = "created_at", skip_serializing)]
    pub board_received_at: Option<u64>,
    /// A report about `ticket` while it was still running (blocked, a notice, a turn of its
    /// own), not the one that finished it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub interim: bool,
    /// When the report arrived, unix seconds; absent on reports saved before it was recorded.
    #[serde(default)]
    pub received_at: Option<u64>,
}
impl Report {
    /// Whether this is the report that finished `ticket`.
    fn finished(&self, ticket: &str) -> bool {
        !self.interim && self.ticket.as_deref() == Some(ticket)
    }
}
#[derive(Clone, Default, Debug, Serialize, Deserialize)]
pub struct State {
    #[serde(default)]
    pub suspended: bool,
    pub agents: BTreeMap<String, Agent>,
    pub tickets: Vec<Ticket>,
    pub reports: Vec<Report>,
    #[serde(default, skip_serializing_if = "Board::is_empty")]
    pub board: Board,
    /// Results of retry-safe requests by request ID, saved with the change they made.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub receipts: BTreeMap<String, Receipt>,
    /// The receipts this board keeps for its own peer sends, by scope and request ID: apart
    /// from `receipts`, so no ID a caller picks can name one.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub peer_receipts: BTreeMap<String, Receipt>,
}
/// A retry-safe request's payload and the answer it got; the same ID and payload get the same
/// answer again.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Receipt {
    pub payload: serde_json::Value,
    pub result: serde_json::Value,
}
/// The keys main writes at each level of the state file. Anything else is the board's, so the
/// check needs no list of board fields and can't miss one added later.
const MAIN_STATE: &[&str] = &["suspended", "agents", "tickets", "reports"];
const MAIN_AGENT: &[&str] = &[
    "name",
    "role",
    "backend",
    "model",
    "effort",
    "permissions",
    "cwd",
    "execution",
    "handle",
    "socket",
    "ready",
    "startup_deadline",
    "blocked",
    "busy",
    "prompt",
    "active",
    "paused",
    "ticket_prompt",
    "session",
    "last_observed_turn",
    "released",
    "context",
    "transcript",
    "reported_turns",
    "imported",
];
const MAIN_TICKET: &[&str] = &[
    "id",
    "cook",
    "text",
    "status",
    "origin",
    "reply_to",
    "queued_at",
];
const MAIN_REPORT: &[&str] = &[
    "id",
    "cook",
    "execution",
    "ticket",
    "prompt",
    "context",
    "text",
    "outcome",
    "acknowledged",
    "sent_to",
    "received_at",
];

/// Drops every key of object `value` that main doesn't write, saying whether there was one.
fn keep_only(value: &mut serde_json::Value, keys: &[&str]) -> bool {
    let Some(fields) = value.as_object_mut() else {
        return false;
    };
    let before = fields.len();
    fields.retain(|key, _| keys.contains(&key.as_str()));
    fields.len() != before
}

/// Reshapes a serialized agent, ticket or report as main writes it, saying whether anything of
/// the board's was dropped.
pub fn agent_as_main(value: &mut serde_json::Value) -> bool {
    keep_only(value, MAIN_AGENT)
}
pub fn ticket_as_main(value: &mut serde_json::Value) -> bool {
    keep_only(value, MAIN_TICKET)
}
pub fn report_as_main(value: &mut serde_json::Value) -> bool {
    keep_only(value, MAIN_REPORT)
}

/// Reshapes a serialized state as main writes it, at every level the board adds to, saying
/// whether anything of the board's was dropped.
pub fn state_as_main(value: &mut serde_json::Value) -> bool {
    let mut dropped = keep_only(value, MAIN_STATE);
    for agent in value["agents"]
        .as_object_mut()
        .into_iter()
        .flat_map(|a| a.values_mut())
    {
        dropped |= agent_as_main(agent);
    }
    for (list, reshape) in [
        ("tickets", ticket_as_main as fn(&mut _) -> bool),
        ("reports", report_as_main),
    ] {
        for item in value[list].as_array_mut().into_iter().flatten() {
            dropped |= reshape(item);
        }
    }
    dropped
}

impl State {
    /// Whether it holds anything main doesn't write, which only the board reads.
    pub fn keeps_board_records(&self) -> Result<bool, serde_json::Error> {
        Ok(state_as_main(&mut serde_json::to_value(self)?))
    }
    /// Moves the times the board recorded before main's onto main's fields, so each ticket and
    /// report has one queue or arrival time.
    pub fn fold_board_times(&mut self) {
        for t in &mut self.tickets {
            t.queued_at = t.queued_at.or(t.board_queued_at.take());
        }
        for r in &mut self.reports {
            r.received_at = r.received_at.or(r.board_received_at.take());
        }
    }
    /// Queues `ticket` under a new ID and returns the ID. The caller has checked its ask link.
    pub fn queue_ticket(&mut self, ticket: Ticket) -> String {
        let id = short_id();
        // A head-chef message is shown by its own thread entry, not as work.
        if !ticket.head_chef {
            self.board.note(
                ticket.ask,
                Event::TicketQueued {
                    ticket: id.clone(),
                    cook: ticket.cook.clone(),
                },
            );
        }
        self.tickets.push(Ticket {
            id: id.clone(),
            status: "queued".into(),
            queued_at: Some(crate::pause::now()),
            ..ticket
        });
        id
    }
    /// Records that cook `name` accepted its active ticket, named by a prompt marker. The sous
    /// completes a ticket on acceptance; a cook's ticket now runs as `prompt`.
    pub fn accept_ticket(&mut self, name: &str, prompt: Option<String>) {
        let Some(a) = self.agents.get_mut(name) else {
            return;
        };
        let Some(t) = a
            .active
            .as_ref()
            .and_then(|id| self.tickets.iter_mut().find(|t| t.id == *id))
        else {
            return;
        };
        let finished = name == "sous";
        if finished {
            t.status = "completed".into();
            t.finished_at = t.finished_at.or(self.board.now());
            a.active = None;
        } else {
            t.status = "delivered".into();
            a.ticket_prompt = prompt;
        }
        let (id, cook, ask, internal) = (t.id.clone(), t.cook.clone(), t.ask, t.head_chef);
        self.ticket_started(&id);
        if finished && !internal {
            self.board.note(
                ask,
                Event::TicketFinished {
                    ticket: id,
                    cook,
                    outcome: "completed".into(),
                },
            );
        }
    }
    /// Records that ticket `id` reached its agent. Only the first confirmation is recorded.
    pub fn ticket_started(&mut self, id: &str) {
        let now = self.board.now();
        let Some(t) = self
            .tickets
            .iter_mut()
            .find(|t| t.id == id && t.started_at.is_none())
        else {
            return;
        };
        t.started_at = now;
        // A head-chef message shows its delivery on its own thread entry.
        if !t.head_chef {
            let (ask, event) = (
                t.ask,
                Event::TicketStarted {
                    ticket: t.id.clone(),
                    cook: t.cook.clone(),
                },
            );
            self.board.note(ask, event);
        }
    }
    pub fn check_in(&mut self, name: &str) {
        let a = self.agents.get_mut(name).unwrap();
        a.ready = true;
        a.startup_deadline = None;
        if a.blocked.as_ref().is_some_and(|b| b.id == "startup") {
            a.blocked = None;
        }
    }
    pub fn block(&mut self, name: &str, id: String, reason: String) {
        if name == "sous" {
            return;
        }
        let a = self.agents.get_mut(name).unwrap();
        if a.blocked.is_some() {
            return;
        }
        a.blocked = Some(Blocked {
            id,
            reason: reason.clone(),
            since: crate::pause::now(),
            reported: true,
        });
        let text = format!("{reason}\nLook at its screen with kitchen peek {name}.");
        self.untracked(
            name,
            format!("attention:{}", uuid::Uuid::new_v4()),
            text,
            "blocked",
        );
    }

    pub fn finish_turn(
        &mut self,
        name: &str,
        prompt: Option<&str>,
        text: String,
        outcome: &str,
        silent: bool,
    ) -> bool {
        let count = self.reports.len();
        let a = self.agents.get_mut(name).unwrap();
        let released = prompt.is_some() && a.released.as_deref() == prompt;
        if released {
            a.released = None;
        }
        let tracked =
            !released && a.ticket_prompt.is_some() && a.ticket_prompt.as_deref() == prompt;
        if !tracked && !released && a.prompt.as_deref() != prompt {
            return false;
        }
        if !released && a.prompt.as_deref() == prompt {
            a.busy = false;
            a.prompt = None;
            a.blocked = None;
        }
        let report_key = format!(
            "{}:{}",
            a.session.as_deref().unwrap_or(&a.execution),
            prompt.unwrap_or("failed")
        );
        if tracked {
            a.ticket_prompt = None;
            if let Some(ticket) = a.active.take() {
                self.report(&ticket, text, outcome);
            }
        } else if name != "sous" && !matches!(a.handle, Handle::Starting) {
            self.untracked(name, report_key, text, outcome);
        }
        if let Some(report) = self.reports.get_mut(count) {
            report.acknowledged = silent;
        }
        true
    }
    /// Records a report that finishes no ticket. With the board on, it names the ticket the
    /// agent is working on, so the board shows it under that ticket's ask.
    pub fn untracked(&mut self, cook: &str, prompt: String, text: String, outcome: &str) {
        if self
            .reports
            .iter()
            .any(|r| r.cook == cook && r.prompt.as_deref() == Some(&prompt))
        {
            return;
        }
        let ticket = self
            .agents
            .get(cook)
            .and_then(|a| a.active.clone())
            .filter(|_| self.board.on);
        let id = uuid::Uuid::new_v4().simple().to_string();
        // The ask's thread shows the report beside the ticket's other events. A replayed one
        // returned above, so it is never noted twice.
        if let Some(t) = ticket
            .as_ref()
            .and_then(|id| self.tickets.iter().find(|t| t.id == *id))
            .filter(|t| !t.head_chef)
        {
            let (ask, event) = (
                t.ask,
                Event::ReportArrived {
                    ticket: t.id.clone(),
                    cook: cook.into(),
                    report: id.clone(),
                    interim: true,
                },
            );
            self.board.note(ask, event);
        }
        self.reports.push(Report {
            id,
            cook: cook.into(),
            execution: self.agents.get(cook).map(|a| a.execution.clone()),
            interim: ticket.is_some(),
            ticket,
            prompt: Some(prompt),
            context: self.agents.get(cook).and_then(|a| a.context.clone()),
            text,
            outcome: outcome.into(),
            acknowledged: false,
            sent_to: None,
            board_received_at: None,
            received_at: Some(crate::pause::now()),
        });
    }
    /// With the board off, reports are shown as they were before it: one about a running ticket
    /// that didn't finish it is untracked again, everywhere it is shown.
    pub fn forget_interim_links(&mut self) {
        for report in self.reports.iter_mut().filter(|r| r.interim) {
            report.ticket = None;
            report.interim = false;
        }
    }
    pub fn report(&mut self, ticket: &str, text: String, outcome: &str) {
        if self.reports.iter().any(|r| r.finished(ticket)) {
            return;
        }
        let now = self.board.now();
        if let Some(t) = self.tickets.iter_mut().find(|t| t.id == ticket) {
            t.status = outcome.into();
            t.finished_at = t.finished_at.or(now);
            let report = uuid::Uuid::new_v4().simple().to_string();
            let events = [
                Event::TicketFinished {
                    ticket: t.id.clone(),
                    cook: t.cook.clone(),
                    outcome: outcome.into(),
                },
                Event::ReportArrived {
                    ticket: t.id.clone(),
                    cook: t.cook.clone(),
                    report: report.clone(),
                    interim: false,
                },
            ];
            // A head-chef message's delivery shows on its own thread entry.
            let ask = t.ask.filter(|_| !t.head_chef);
            self.reports.push(Report {
                id: report,
                cook: t.cook.clone(),
                execution: self.agents.get(&t.cook).map(|a| a.execution.clone()),
                ticket: Some(t.id.clone()),
                prompt: None,
                context: self.agents.get(&t.cook).and_then(|a| a.context.clone()),
                text,
                outcome: outcome.into(),
                acknowledged: false,
                sent_to: None,
                board_received_at: None,
                interim: false,
                received_at: Some(crate::pause::now()),
            });
            for event in events {
                self.board.note(ask, event);
            }
        }
    }
}

pub fn short_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..8].to_owned()
}
pub fn short(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

impl Report {
    pub fn prefix<'a>(&'a self, reports: &[Report]) -> &'a str {
        let len = reports
            .iter()
            .filter(|r| r.id != self.id)
            .map(|r| {
                r.id.bytes()
                    .zip(self.id.bytes())
                    .take_while(|(a, b)| a == b)
                    .count()
                    + 1
            })
            .max()
            .unwrap_or(0)
            .max(8)
            .min(self.id.len());
        &self.id[..len]
    }
    /// As a reply shows it; with the board off, only the fields main shows.
    pub fn public(&self, reports: &[Report], board: bool) -> serde_json::Value {
        let mut value = self.shown(board);
        value["id"] = serde_json::json!(self.prefix(reports));
        value["ticket"] = serde_json::json!(self.ticket.as_deref().map(short));
        value
    }
    /// The whole report; with the board off, only the fields main shows.
    pub fn shown(&self, board: bool) -> serde_json::Value {
        let mut value = serde_json::to_value(self).unwrap();
        if !board {
            report_as_main(&mut value);
        }
        value
    }
}
impl Agent {
    /// As a reply shows it; with the board off, only the fields main shows.
    pub fn shown(&self, board: bool) -> serde_json::Value {
        let mut value = serde_json::to_value(self).unwrap();
        if !board {
            agent_as_main(&mut value);
        }
        value
    }
}
impl Ticket {
    /// As a reply shows it; with the board off, only the fields main shows.
    pub fn public(&self, board: bool) -> serde_json::Value {
        let mut value = serde_json::to_value(self).unwrap();
        if !board {
            ticket_as_main(&mut value);
        }
        value["id"] = serde_json::json!(short(&self.id));
        value
    }
}
