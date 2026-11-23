//! The board model: one supervisor snapshot read into owned records, with every string made
//! plain text before anything sees it, and what the board derives from it, computed once here.
//!
//! The model is rebuilt whole from each snapshot, so nothing may hold a row position across
//! snapshots; items are named by [`Item`]. Thread entries are only ever appended, so an entry's
//! position in `entries` is a stable ID.

use crate::{
    board::{
        Ask, AskId, AskState, Author, Delivery, Entry, Event, Question, QuestionId, QuestionState,
        Via,
    },
    state::{Report, Ticket},
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A stable name for one thing on the board, for selection and actions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    Ask(AskId),
    Question(QuestionId),
    /// A ticket by its ID.
    Ticket(String),
    /// An unread report by the ID the snapshot gives it.
    Report(String),
    /// A cook by name, for a cook that is blocked.
    Cook(String),
    /// A thread entry by its position in [`Model::entries`].
    Entry(usize),
}

/// An ask with what the supervisor derives for it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AskRow {
    #[serde(flatten)]
    pub ask: Ask,
    /// Levels below the top of the tree.
    pub depth: usize,
    /// The head chef has an open question on it.
    pub waiting: bool,
    /// The head chef's latest message in its thread has no sous reply after it.
    pub owed: bool,
    pub open_questions: Vec<QuestionId>,
    /// Its work tickets, oldest first; head-chef messages are not among them.
    pub tickets: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct EntryRow {
    #[serde(flatten)]
    pub entry: Entry,
    /// How far a head-chef message or board answer has got to the sous.
    #[serde(default)]
    pub delivery: Option<Delivery>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct AgentRow {
    pub name: String,
    #[serde(default)]
    pub active: Option<String>,
    #[serde(default)]
    pub blocked: Option<String>,
}

/// Something the sous owes, with the item it is about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Owed {
    pub item: Item,
    pub ask: Option<AskId>,
    pub kind: OwedKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OwedKind {
    /// A cook stopped and is waiting for the sous.
    Blocked { cook: String, reason: String },
    /// A finished report the sous hasn't read.
    Unread { cook: String, outcome: String },
    /// A head-chef message or board answer that hasn't reached the sous yet.
    Undelivered(Delivery),
    /// A delivered head-chef message the sous hasn't replied to in its thread.
    Unanswered,
}

#[derive(Debug, Deserialize)]
struct Wire {
    revision: u64,
    #[serde(default)]
    history: String,
    asks: Vec<AskRow>,
    questions: Vec<Question>,
    entries: Vec<EntryRow>,
    agents: Vec<AgentRow>,
    tickets: Vec<Ticket>,
    reports: Vec<Report>,
}

/// One board snapshot and everything derived from it.
#[derive(Debug, Default)]
pub struct Model {
    pub revision: u64,
    /// Which board the IDs belong to; it changes when the kitchen is closed and opened again.
    pub history: String,
    /// Every ask in tree order, done and dropped included.
    pub asks: Vec<AskRow>,
    pub questions: Vec<Question>,
    /// Every thread entry, oldest first.
    pub entries: Vec<EntryRow>,
    pub agents: Vec<AgentRow>,
    pub tickets: Vec<Ticket>,
    /// Reports the sous hasn't read.
    pub reports: Vec<Report>,
    /// Open questions, in ask tree order.
    pub waiting: Vec<QuestionId>,
    pub owed: Vec<Owed>,
    /// Cook tickets being worked on, earliest started first.
    pub working: Vec<String>,
    /// Cook tickets waiting for their cook, oldest first.
    pub queued: Vec<String>,
    /// Finished cook tickets, newest first.
    pub done: Vec<String>,
}

impl Model {
    /// Reads a snapshot line's JSON, making every string in it plain text first.
    pub fn from_snapshot(mut value: Value) -> Result<Model> {
        plain_value(&mut value);
        let wire: Wire = serde_json::from_value(value).context("invalid board snapshot")?;
        let mut model = Model {
            revision: wire.revision,
            history: wire.history,
            asks: wire.asks,
            questions: wire.questions,
            entries: wire.entries,
            agents: wire.agents,
            tickets: wire.tickets,
            reports: wire.reports,
            ..Model::default()
        };
        model.derive();
        Ok(model)
    }

    fn derive(&mut self) {
        self.waiting = self
            .asks
            .iter()
            .flat_map(|a| a.open_questions.iter().copied())
            .collect();
        let cook_tickets = || self.tickets.iter().filter(|t| t.cook != "sous");
        let mut working: Vec<_> = cook_tickets()
            .filter(|t| matches!(t.status.as_str(), "delivering" | "delivered"))
            .collect();
        working.sort_by_key(|t| t.started_at);
        let mut done: Vec<_> = cook_tickets()
            .filter(|t| !matches!(t.status.as_str(), "queued" | "delivering" | "delivered"))
            .collect();
        // Newest first; tickets from before the board have no time and go last.
        done.sort_by_key(|t| std::cmp::Reverse(t.finished_at));
        self.working = working.into_iter().map(|t| t.id.clone()).collect();
        self.done = done.into_iter().map(|t| t.id.clone()).collect();
        self.queued = cook_tickets()
            .filter(|t| t.status == "queued")
            .map(|t| t.id.clone())
            .collect();
        self.owed = self.derive_owed();
    }

    fn derive_owed(&self) -> Vec<Owed> {
        let mut owed: Vec<Owed> = self
            .agents
            .iter()
            .filter_map(|a| {
                let reason = a.blocked.clone()?;
                Some(Owed {
                    item: Item::Cook(a.name.clone()),
                    ask: a.active.as_deref().and_then(|t| self.ticket(t)?.ask),
                    kind: OwedKind::Blocked {
                        cook: a.name.clone(),
                        reason,
                    },
                })
            })
            .collect();
        owed.extend(self.reports.iter().map(|r| Owed {
            item: Item::Report(r.id.clone()),
            ask: r.ticket.as_deref().and_then(|t| self.ticket(t)?.ask),
            kind: OwedKind::Unread {
                cook: r.cook.clone(),
                outcome: r.outcome.clone(),
            },
        }));
        for (index, row) in self.entries.iter().enumerate() {
            let ask = row.entry.ask;
            let from_head_chef = match &row.entry.event {
                Event::Message { from, .. } => *from == Author::HeadChef,
                Event::QuestionAnswered { via, .. } => *via == Via::Board,
                _ => false,
            };
            let kind = match row.delivery {
                _ if !from_head_chef => continue,
                Some(Delivery::Delivered) if self.last_unanswered(ask) == Some(index) => {
                    OwedKind::Unanswered
                }
                Some(Delivery::Delivered) | None => continue,
                Some(delivery) => OwedKind::Undelivered(delivery),
            };
            owed.push(Owed {
                item: Item::Entry(index),
                ask: Some(ask),
                kind,
            });
        }
        owed
    }

    /// The head chef's latest message in `ask`'s thread, when the sous owes a reply to it.
    fn last_unanswered(&self, ask: AskId) -> Option<usize> {
        if !self.ask(ask)?.owed {
            return None;
        }
        self.entries.iter().rposition(|row| {
            row.entry.ask == ask
                && matches!(
                    row.entry.event,
                    Event::Message {
                        from: Author::HeadChef,
                        ..
                    }
                )
        })
    }

    pub fn ask(&self, id: AskId) -> Option<&AskRow> {
        self.asks.iter().find(|a| a.ask.id == id)
    }
    pub fn question(&self, id: QuestionId) -> Option<&Question> {
        self.questions.iter().find(|q| q.id == id)
    }
    pub fn ticket(&self, id: &str) -> Option<&Ticket> {
        self.tickets.iter().find(|t| t.id == id)
    }
    pub fn report(&self, id: &str) -> Option<&Report> {
        self.reports.iter().find(|r| r.id == id)
    }
    /// Why the cook on a working ticket is blocked, when it is.
    pub fn blocked_on(&self, ticket: &str) -> Option<&str> {
        self.agents
            .iter()
            .find(|a| a.active.as_deref() == Some(ticket))
            .and_then(|a| a.blocked.as_deref())
    }
    /// The unread report for a ticket, when there is one.
    pub fn report_for(&self, ticket: &str) -> Option<&Report> {
        self.reports
            .iter()
            .find(|r| r.ticket.as_deref() == Some(crate::state::short(ticket)))
    }
    /// The ID of a ticket's report to show: the one that finished it, else its newest from
    /// while it ran.
    pub fn latest_report(&self, ticket: &str) -> Option<&str> {
        let mut reports: Vec<(&str, bool)> = self
            .entries
            .iter()
            .rev()
            .filter_map(|row| match &row.entry.event {
                Event::ReportArrived {
                    ticket: of,
                    report,
                    interim,
                    ..
                } if of == ticket => Some((report.as_str(), *interim)),
                _ => None,
            })
            .collect();
        reports.sort_by_key(|(_, interim)| *interim);
        reports.first().map(|(id, _)| *id)
    }
    /// Report `id` while the sous hasn't read it; the snapshot names an unread report by the
    /// shortest prefix that tells it apart.
    pub fn unread_report(&self, id: &str) -> Option<&Report> {
        self.reports
            .iter()
            .find(|r| !r.id.is_empty() && id.starts_with(r.id.as_str()))
    }
    /// The ID that tells an owed item apart from others on its ask, as its row shows it and
    /// `/` finds it: an unread report's, a head-chef message's delivery ticket's, a blocked
    /// cook's ticket's.
    pub fn owed_id(&self, item: &Item) -> Option<String> {
        let id = match item {
            Item::Report(id) => id.as_str(),
            Item::Entry(index) => self.delivery_ticket(*index)?,
            Item::Cook(name) => self.agent(name)?.active.as_deref()?,
            _ => return None,
        };
        Some(crate::state::short(id).to_owned())
    }
    /// The ticket carrying a head-chef message or board answer to the sous.
    pub fn delivery_ticket(&self, entry: usize) -> Option<&str> {
        match &self.entries.get(entry)?.entry.event {
            Event::Message { ticket, .. } | Event::QuestionAnswered { ticket, .. } => {
                ticket.as_deref()
            }
            _ => None,
        }
    }
    pub fn agent(&self, name: &str) -> Option<&AgentRow> {
        self.agents.iter().find(|a| a.name == name)
    }

    /// The ask an item belongs to; `None` for an unlinked ticket or an idle cook.
    pub fn ask_of(&self, item: &Item) -> Option<AskId> {
        match item {
            Item::Ask(id) => Some(*id),
            Item::Question(id) => self.question(*id).map(|q| q.ask),
            Item::Ticket(id) => self.ticket(id)?.ask,
            Item::Report(id) => self.ticket(self.report(id)?.ticket.as_deref()?)?.ask,
            Item::Cook(name) => self.ticket(self.agent(name)?.active.as_deref()?)?.ask,
            Item::Entry(index) => self.entries.get(*index).map(|row| row.entry.ask),
        }
    }

    /// The agent working, or who worked, on an item; `None` for an ask or a question.
    pub fn cook_of(&self, item: &Item) -> Option<&str> {
        match item {
            Item::Ticket(id) => self.ticket(id).map(|t| t.cook.as_str()),
            Item::Cook(name) => self.agent(name).map(|a| a.name.as_str()),
            Item::Report(id) => self.report(id).map(|r| r.cook.as_str()),
            Item::Entry(index) => match &self.entries.get(*index)?.entry.event {
                Event::TicketQueued { cook, .. }
                | Event::TicketStarted { cook, .. }
                | Event::TicketFinished { cook, .. }
                | Event::ReportArrived { cook, .. } => Some(cook),
                _ => None,
            },
            Item::Ask(_) | Item::Question(_) => None,
        }
    }

    /// Thread entries of `ask` with their positions, oldest first.
    pub fn thread(&self, ask: AskId) -> impl Iterator<Item = (usize, &EntryRow)> {
        self.entries
            .iter()
            .enumerate()
            .filter(move |(_, row)| row.entry.ask == ask)
    }

    /// Asks the board lists: dropped ones are folded away.
    pub fn shown_asks(&self) -> impl Iterator<Item = &AskRow> {
        self.asks
            .iter()
            .filter(|a| a.ask.state != AskState::Dropped)
    }

    /// Open questions of `ask`.
    pub fn open_questions(&self, ask: AskId) -> impl Iterator<Item = &Question> {
        self.questions
            .iter()
            .filter(move |q| q.ask == ask && q.state == QuestionState::Open)
    }
}

/// The first line of `text`, for one-line rows.
pub fn first_line(text: &str) -> &str {
    text.lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim()
}

/// A short age such as `now`, `4m`, `3h` or `2d`.
pub fn age(now: u64, then: u64) -> String {
    match now.saturating_sub(then) {
        s if s < 60 => "now".into(),
        s if s < 3600 => format!("{}m", s / 60),
        s if s < 86_400 => format!("{}h", s / 3600),
        s => format!("{}d", s / 86_400),
    }
}

/// Makes every string in `value` plain text.
fn plain_value(value: &mut Value) {
    match value {
        Value::String(text) => *text = plain(text),
        Value::Array(items) => items.iter_mut().for_each(plain_value),
        Value::Object(fields) => fields.values_mut().for_each(plain_value),
        _ => {}
    }
}

/// `text` without terminal escape sequences, control characters or bidirectional overrides.
/// Newlines stay; a tab becomes spaces. Ticket, report and message text comes from agents and
/// people, and the board writes it to a terminal.
pub fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\n' => out.push('\n'),
            '\t' => out.push_str("    "),
            // ESC starts a sequence named by the next character.
            '\u{1b}' => match chars.next() {
                Some('[') => skip_csi(&mut chars),
                Some(']' | 'P' | 'X' | '^' | '_') => skip_string(&mut chars),
                _ => {}
            },
            // The same sequences from their one-character C1 introducers.
            '\u{9b}' => skip_csi(&mut chars),
            '\u{9d}' | '\u{90}' | '\u{98}' | '\u{9e}' | '\u{9f}' => skip_string(&mut chars),
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => {}
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// One line of plain text, for a header, hint or status message.
pub fn plain_line(text: &str) -> String {
    plain(text).split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Skips a control sequence's parameters and its one final character.
fn skip_csi(chars: &mut std::iter::Peekable<std::str::Chars>) {
    for c in chars.by_ref() {
        if ('\u{40}'..='\u{7e}').contains(&c) {
            break;
        }
    }
}

/// Skips an OSC, DCS, SOS, PM or APC payload up to its terminator: BEL, ESC \ or ST.
fn skip_string(chars: &mut std::iter::Peekable<std::str::Chars>) {
    while let Some(c) = chars.next() {
        match c {
            '\u{7}' | '\u{9c}' => break,
            '\u{1b}' => {
                if chars.peek() == Some(&'\\') {
                    chars.next();
                }
                break;
            }
            _ => {}
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::{
        board::{Choice, Reply},
        state::State,
    };

    /// A board-on state with a nested ask, a question, a cook's ticket and report, and head-chef
    /// messages in each delivery state.
    pub fn state() -> State {
        let mut state = State::default();
        state.board.on = true;
        state.board.history = "first".into();
        let a1 = state
            .create_ask(
                "Fix the login bug",
                None,
                None,
                crate::board::Source::HeadChef,
            )
            .unwrap();
        let a2 = state
            .create_ask("Add a test", Some(a1), None, crate::board::Source::HeadChef)
            .unwrap();
        let a3 = state
            .create_ask("Old idea", None, None, crate::board::Source::HeadChef)
            .unwrap();
        state
            .update_ask(
                a3,
                &crate::board::AskChanges {
                    state: Some(crate::board::StateChange::Drop("not needed".into())),
                    ..Default::default()
                },
            )
            .unwrap();
        state
            .file_question(
                a1,
                "Ship today, or wait for review?",
                vec![
                    Choice {
                        label: "Ship today".into(),
                        reason: "users are locked out".into(),
                    },
                    Choice {
                        label: "Wait".into(),
                        reason: "touches sessions".into(),
                    },
                ],
                1,
            )
            .unwrap();
        let ticket = state.queue_ticket(Ticket {
            cook: "eng".into(),
            text: "Write a failing test\nfor the login bug.".into(),
            ask: Some(a2),
            ..Ticket::default()
        });
        state.report(&ticket, "DONE: test is red".into(), "completed");
        state.queue_ticket(Ticket {
            cook: "qa".into(),
            text: "Check the fix".into(),
            ask: Some(a1),
            ..Ticket::default()
        });
        // A delivered message the sous answered, then one it hasn't, then one still queued.
        let sent = state
            .post(a2, Author::HeadChef, "Is it red?")
            .unwrap()
            .unwrap();
        deliver(&mut state, &sent);
        state.post(a2, Author::Sous, "Yes").unwrap();
        let sent = state
            .post(a2, Author::HeadChef, "Then fix it")
            .unwrap()
            .unwrap();
        deliver(&mut state, &sent);
        state.post(a1, Author::HeadChef, "Any news?").unwrap();
        state
    }

    fn deliver(state: &mut State, ticket: &str) {
        let t = state.tickets.iter_mut().find(|t| t.id == ticket).unwrap();
        t.status = "completed".into();
    }

    /// `text` with every short ticket ID (eight hex characters standing alone) as `#id`, so
    /// screens built from random ticket IDs can be compared.
    pub fn mask_ids(text: &str) -> String {
        let chars: Vec<char> = text.chars().collect();
        let mut out = String::new();
        let mut i = 0;
        while i < chars.len() {
            let alone = |at: usize| at >= chars.len() || !chars[at].is_ascii_alphanumeric();
            let start = i == 0 || !chars[i - 1].is_ascii_alphanumeric();
            let hex = chars.len() - i >= 8
                && chars[i..i + 8]
                    .iter()
                    .all(|c| c.is_ascii_digit() || ('a'..='f').contains(c));
            if start && hex && alone(i + 8) {
                out.push_str("#id");
                i += 8;
            } else {
                out.push(chars[i]);
                i += 1;
            }
        }
        out
    }

    pub fn model(state: &State) -> Model {
        let value = serde_json::to_value(state.snapshot(7, &Default::default()).unwrap()).unwrap();
        Model::from_snapshot(crate::protocol::stamp(&value).unwrap()).unwrap()
    }

    #[test]
    fn a_snapshot_reads_back_with_what_the_board_derives() {
        let state = state();
        let model = model(&state);
        assert_eq!(model.revision, 7);
        assert_eq!(model.waiting, vec![QuestionId(1)]);
        assert_eq!(model.queued.len(), 1);
        assert_eq!(model.done.len(), 1);
        let ids: Vec<_> = model.shown_asks().map(|a| a.ask.id).collect();
        assert_eq!(
            ids,
            vec![AskId(1), AskId(2)],
            "the dropped ask is folded away"
        );
        let kinds: Vec<_> = model.owed.iter().map(|o| (o.ask, o.kind.clone())).collect();
        assert_eq!(
            kinds,
            vec![
                (
                    Some(AskId(2)),
                    OwedKind::Unread {
                        cook: "eng".into(),
                        outcome: "completed".into()
                    }
                ),
                (Some(AskId(2)), OwedKind::Unanswered),
                (Some(AskId(1)), OwedKind::Undelivered(Delivery::Queued)),
            ]
        );
        let done = model.done[0].clone();
        assert_eq!(model.ask_of(&Item::Ticket(done.clone())), Some(AskId(2)));
        assert!(model.report_for(&done).is_some());
    }

    #[test]
    fn a_board_answer_is_owed_until_it_reaches_the_sous() {
        let mut state = state();
        state
            .answer_question(QuestionId(1), &Reply::Choice(1), Via::Board)
            .unwrap();
        let model = model(&state);
        assert!(model.waiting.is_empty());
        assert!(model.owed.iter().any(|o| o.ask == Some(AskId(1))
            && o.kind == OwedKind::Undelivered(Delivery::Queued)
            && matches!(
                model.entries[match o.item {
                    Item::Entry(i) => i,
                    _ => unreachable!(),
                }]
                .entry
                .event,
                Event::QuestionAnswered { .. }
            )));
    }

    #[test]
    fn plain_text_drops_escapes_and_controls_but_keeps_lines() {
        assert_eq!(
            plain(
                "a\u{1b}[31mred\u{1b}[0m\tb\r\nc\u{7}\u{1b}]0;title\u{7}d\u{202e}e\u{1b}]8;;x\u{1b}\\f"
            ),
            "ared    b\ncdef"
        );
        // The one-character C1 forms carry the same payloads, and ST ends a string.
        assert_eq!(
            plain("a\u{9b}31mb\u{9d}0;title\u{9c}c\u{90}q\u{1b}\\d\u{9f}x\u{7}e"),
            "abcde"
        );
        assert_eq!(plain_line(" two\n lines\u{1b}[K "), "two lines");
        let mut state = state();
        state.tickets[0].text = "\u{1b}[2Jwipe\u{1b}[H".into();
        assert_eq!(model(&state).tickets[0].text, "wipe");
    }
}
