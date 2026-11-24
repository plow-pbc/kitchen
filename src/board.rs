//! The kitchen board: the head chef's asks, the questions the sous needs him to decide, and one
//! thread per ask. The records live in `State` beside tickets and reports.
//!
//! Every change goes through a `State` method here, and that method appends the ask's thread
//! entry in the same step, so an entry exists exactly when its record changed. Methods check
//! everything before they change anything, so a refusal leaves state untouched. With the board
//! off (`Board::on` false) nothing records entries or timestamps, and the supervisor refuses
//! every board request before it reaches these methods.

use crate::state::{State, Ticket};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    fmt,
    str::FromStr,
};

/// Defines a per-kitchen record ID shown as a letter and a number (`A3`, `Q2`).
macro_rules! record_id {
    ($name:ident, $letter:literal, $what:literal, $list:literal) => {
        #[derive(
            Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
        )]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(pub u32);
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}{}", $letter, self.0)
            }
        }
        impl FromStr for $name {
            type Err = anyhow::Error;
            fn from_str(text: &str) -> Result<Self> {
                text.strip_prefix($letter)
                    .or_else(|| text.strip_prefix(&$letter.to_lowercase()))
                    .and_then(|n| n.parse().ok())
                    .filter(|n| *n > 0)
                    .map($name)
                    .with_context(|| {
                        format!(
                            "invalid {} ID {text}; use an ID like {}3 from {}",
                            $what, $letter, $list
                        )
                    })
            }
        }
        impl TryFrom<String> for $name {
            type Error = anyhow::Error;
            fn try_from(text: String) -> Result<Self> {
                text.parse()
            }
        }
        impl From<$name> for String {
            fn from(id: $name) -> String {
                id.to_string()
            }
        }
    };
}
record_id!(AskId, "A", "ask", "kitchen ask list");
record_id!(QuestionId, "Q", "question", "kitchen question list");

/// The board's records. Saved inside `State`; empty when the board has never been used.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Board {
    /// Whether this supervisor runs with the board on, decided once at start. Not saved.
    #[serde(skip)]
    pub on: bool,
    /// Names this board's records for as long as they last, so a viewer can tell a kitchen
    /// that was closed and opened again, whose `A1` is a different ask, from the one it knew.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub history: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub asks: Vec<Ask>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub questions: Vec<Question>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entries: Vec<Entry>,
    /// Peer tickets this kitchen sent for one of its asks, so a reply finds its ask.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outgoing: Vec<Outgoing>,
    /// The last ask and question numbers handed out; IDs are never reused.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub last_ask: u32,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub last_question: u32,
}
fn is_zero(n: &u32) -> bool {
    *n == 0
}
impl Board {
    pub fn is_empty(&self) -> bool {
        self.asks.is_empty() && self.last_ask == 0 && self.last_question == 0
    }
    /// Appends a thread entry for `ask`. Records nothing with the board off or without an ask.
    pub fn note(&mut self, ask: Option<AskId>, event: Event) {
        if let Some(ask) = ask.filter(|_| self.on) {
            self.entries.push(Entry {
                ask,
                at: crate::pause::now(),
                event,
            });
        }
    }
    /// The current time when the board is on, for record timestamps.
    pub fn now(&self) -> Option<u64> {
        self.on.then(crate::pause::now)
    }
    pub fn ask(&self, id: AskId) -> Result<&Ask> {
        self.asks.iter().find(|a| a.id == id).with_context(|| {
            format!("unknown ask {id}; run kitchen ask list --state all for every ask's ID")
        })
    }
    fn ask_mut(&mut self, id: AskId) -> &mut Ask {
        self.asks
            .iter_mut()
            .find(|a| a.id == id)
            .expect("invariant: the ask was looked up before it changes")
    }
    pub fn question(&self, id: QuestionId) -> Result<&Question> {
        self.questions.iter().find(|q| q.id == id).with_context(|| {
            format!("unknown question {id}; run kitchen question list --state all for current IDs")
        })
    }
    fn question_mut(&mut self, id: QuestionId) -> &mut Question {
        self.questions
            .iter_mut()
            .find(|q| q.id == id)
            .expect("invariant: the question was looked up before it changes")
    }
    /// An open ask, or a refusal that says how to reopen it.
    pub fn open_ask(&self, id: AskId) -> Result<&Ask> {
        let ask = self.ask(id)?;
        if ask.state != AskState::Open {
            bail!(
                "Refused: ask {id} is {}. Run kitchen ask update {id} --reopen, then run this again; or use an open ask from kitchen ask list.",
                ask.state.word()
            );
        }
        Ok(ask)
    }
    fn siblings(&self, parent: Option<AskId>) -> impl Iterator<Item = &Ask> {
        self.asks.iter().filter(move |a| a.parent == parent)
    }
    /// Whether `ask` is `ancestor` or sits anywhere under it.
    fn within(&self, mut ask: AskId, ancestor: AskId) -> bool {
        loop {
            if ask == ancestor {
                return true;
            }
            match self
                .asks
                .iter()
                .find(|a| a.id == ask)
                .and_then(|a| a.parent)
            {
                Some(parent) => ask = parent,
                None => return false,
            }
        }
    }
    /// Takes `id` out of its sibling order, closing the gap it leaves.
    fn unrank(&mut self, id: AskId) {
        let (parent, rank) = {
            let a = self.ask_mut(id);
            (a.parent, a.rank)
        };
        for a in self.asks.iter_mut() {
            if a.parent == parent && a.id != id && a.rank > rank {
                a.rank -= 1;
            }
        }
    }
    /// Puts `id` at 1-based `rank` among the children of `parent`, making room for it.
    fn rank_at(&mut self, id: AskId, parent: Option<AskId>, rank: usize) {
        for a in self.asks.iter_mut() {
            if a.parent == parent && a.id != id && a.rank >= rank {
                a.rank += 1;
            }
        }
        let a = self.ask_mut(id);
        a.parent = parent;
        a.rank = rank;
    }
    /// The open asks, for a refusal that needs the caller to pick one.
    pub fn open_list(&self) -> String {
        let open: Vec<_> = self
            .asks
            .iter()
            .filter(|a| a.state == AskState::Open)
            .map(|a| format!("{} {}", a.id, a.title))
            .collect();
        if open.is_empty() {
            "none".into()
        } else {
            open.join("; ")
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Ask {
    pub id: AskId,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<AskId>,
    /// 1-based position among the asks that share its parent.
    pub rank: usize,
    pub source: Source,
    pub state: AskState,
    /// Why the ask was dropped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// An HTML page the sous made to explain the ask.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explainer: Option<Explainer>,
    pub created_at: u64,
    pub updated_at: u64,
}

/// A link to an explainer: an absolute file path or an http(s) URL.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Explainer {
    pub link: String,
    /// When the sous last attached it, which a refreshed page renews.
    pub set_at: u64,
}

/// Who asked: the head chef, or another kitchen through a peer ticket.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    HeadChef,
    Kitchen(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum AskState {
    Open,
    Done,
    Dropped,
}
impl AskState {
    fn word(self) -> &'static str {
        match self {
            AskState::Open => "open",
            AskState::Done => "done",
            AskState::Dropped => "dropped",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Question {
    pub id: QuestionId,
    pub ask: AskId,
    pub text: String,
    pub options: Vec<Choice>,
    /// 1-based index of the recommended option.
    pub recommend: usize,
    pub state: QuestionState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<Answer>,
    /// Why the question was withdrawn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub created_at: u64,
    pub updated_at: u64,
}

/// One option the head chef can pick, with the short reason for it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choice {
    pub label: String,
    pub reason: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum QuestionState {
    Open,
    Answered,
    Withdrawn,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    /// 1-based option the head chef picked, or none for a free-text answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choice: Option<usize>,
    /// The picked option's label, or the free-text answer.
    pub text: String,
    pub via: Via,
    pub at: u64,
    /// The message that told the sous about a board answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ticket: Option<String>,
}

/// Where the head chef gave an answer: on the board, or in chat (recorded by the sous).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Via {
    Board,
    Chat,
}

/// What the head chef said: one of the options, or his own words.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reply {
    Choice(usize),
    Text(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Author {
    HeadChef,
    Sous,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    pub ask: AskId,
    pub at: u64,
    #[serde(flatten)]
    pub event: Event,
}

/// One thread entry: a message, or a change kitchen records itself.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Event {
    /// A head-chef message travels as `ticket` to the sous.
    Message {
        from: Author,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ticket: Option<String>,
    },
    AskCreated {
        title: String,
        source: Source,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent: Option<AskId>,
    },
    AskRetitled {
        title: String,
    },
    AskMoved {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent: Option<AskId>,
    },
    AskRanked {
        rank: usize,
    },
    AskDone,
    AskDropped {
        reason: String,
    },
    AskReopened,
    /// An explainer was attached or refreshed, or (with no link) detached.
    ExplainerSet {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        link: Option<String>,
    },
    TicketQueued {
        ticket: String,
        cook: String,
    },
    TicketStarted {
        ticket: String,
        cook: String,
    },
    /// The ticket reached its final state: completed when its agent finished it (the sous
    /// completes a ticket on acceptance), or interrupted, paused and the like.
    TicketFinished {
        ticket: String,
        cook: String,
        outcome: String,
    },
    /// A report about the ticket arrived; the full text is in the report.
    ReportArrived {
        ticket: String,
        cook: String,
        report: String,
        /// A report from while the ticket ran (blocked, a notice), not the one that finished it.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        interim: bool,
    },
    /// Recorded in both the old and the new ask's thread.
    TicketRelinked {
        ticket: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<AskId>,
        to: AskId,
    },
    PeerTicketSent {
        ticket: String,
        kitchen: String,
    },
    /// This kitchen answered `answer_to`, a peer ticket it received, with `ticket` in `kitchen`.
    AnswerSent {
        ticket: String,
        kitchen: String,
        answer_to: String,
    },
    QuestionFiled {
        question: QuestionId,
    },
    QuestionAnswered {
        question: QuestionId,
        answer: String,
        via: Via,
        /// The message telling the sous about a board answer.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ticket: Option<String>,
    },
    QuestionWithdrawn {
        question: QuestionId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
}

/// A ticket this kitchen sent to another kitchen's sous for one of its asks.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Outgoing {
    pub ticket: String,
    pub kitchen: String,
    /// The receiving kitchen's folder, which its reply names as its origin. Records saved
    /// before it was kept have none and match a reply by ticket ID alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance: Option<std::path::PathBuf>,
    pub ask: AskId,
}

/// The changes one `ask update` makes, applied in field order.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AskChanges {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// `Some(None)` moves the ask to the top level.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub parent: Option<Option<AskId>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rank: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<StateChange>,
    /// `Some(None)` detaches the explainer. Attaching one again, even the same link, records a
    /// refresh.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub explainer: Option<Option<String>>,
}

/// Reads a field that is present, even as `null`, as `Some`: for these changes `null` means
/// "set to nothing", while a missing field means "leave it". Serde's default reads both as
/// `None`.
fn present<'de, D, T>(deserializer: D) -> std::result::Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StateChange {
    Done,
    Reopen,
    Drop(String),
}

/// The one refusal of an explainer link. It doesn't repeat the link, which the CLI has already
/// made absolute and so would not be what was typed.
pub const EXPLAINER_REFUSED: &str =
    "Refused: pass an existing HTML file or a full https:// or http:// URL.";

/// An explainer link as stored: an http(s) URL, or the absolute path of a file that exists.
/// The CLI resolves a relative path against the caller's folder before sending it.
fn explainer_link(link: &str) -> Result<String> {
    let link = nonblank(link, "the explainer link")?;
    let usable = match ["https://", "http://"]
        .iter()
        .find_map(|s| link.strip_prefix(s))
    {
        Some(rest) => url_host(rest).is_some() && !link.chars().any(char::is_whitespace),
        None => {
            let path = std::path::Path::new(&link);
            let html = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("html") || e.eq_ignore_ascii_case("htm"));
            path.is_absolute() && path.is_file() && html
        }
    };
    if !usable {
        bail!("{EXPLAINER_REFUSED}");
    }
    Ok(link)
}

/// The host of a URL whose scheme has been taken off: what comes before the path, query or
/// fragment, without any user name or port. None when there is no host to reach.
fn url_host(rest: &str) -> Option<&str> {
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority.rsplit('@').next().unwrap_or_default();
    let host = match host.strip_prefix('[') {
        // An IPv6 address keeps its colons inside brackets.
        Some(v6) => v6.split(']').next().unwrap_or_default(),
        None => host.split(':').next().unwrap_or_default(),
    };
    let valid = |c: char| c.is_ascii_alphanumeric() || "-._:".contains(c);
    (!host.is_empty() && host.chars().all(valid)).then_some(host)
}

fn nonblank(text: &str, what: &str) -> Result<String> {
    let text = text.trim();
    if text.is_empty() {
        bail!("Refused: {what} is empty; give it some text.");
    }
    Ok(text.to_owned())
}

impl State {
    /// Creates an ask under `parent` (top level when none) at 1-based `rank`, last by default.
    pub fn create_ask(
        &mut self,
        title: &str,
        parent: Option<AskId>,
        rank: Option<usize>,
        source: Source,
    ) -> Result<AskId> {
        let title = nonblank(title, "the ask title")?;
        if let Some(parent) = parent {
            self.board.open_ask(parent)?;
        }
        let last = self.board.siblings(parent).count() + 1;
        let rank = rank.unwrap_or(last);
        if !(1..=last).contains(&rank) {
            bail!("Refused: rank {rank} is out of range; use 1 to {last}.");
        }
        let now = crate::pause::now();
        let id = AskId(self.board.last_ask + 1);
        self.board.last_ask = id.0;
        self.board.asks.push(Ask {
            id,
            title: title.clone(),
            parent,
            rank: last,
            source: source.clone(),
            state: AskState::Open,
            reason: None,
            explainer: None,
            created_at: now,
            updated_at: now,
        });
        self.board.rank_at(id, parent, rank);
        self.board.note(
            Some(id),
            Event::AskCreated {
                title,
                source,
                parent,
            },
        );
        Ok(id)
    }

    /// Applies `changes` to ask `id`. A change that is already in effect does nothing.
    pub fn update_ask(&mut self, id: AskId, changes: &AskChanges) -> Result<()> {
        let ask = self.board.ask(id)?.clone();
        let title = changes
            .title
            .as_deref()
            .map(|t| nonblank(t, "the ask title"))
            .transpose()?;
        let parent = changes.parent.unwrap_or(ask.parent);
        let moved = parent != ask.parent;
        if let Some(target) = parent {
            self.board.ask(target)?;
            if self.board.within(target, id) {
                bail!(
                    "Refused: {target} is {id} or sits under it, so the move would make a loop. Pick a parent outside {id}, or use --root."
                );
            }
        }
        let last = self.board.siblings(parent).filter(|a| a.id != id).count() + 1;
        let rank = changes.rank.unwrap_or(if moved { last } else { ask.rank });
        if !(1..=last).contains(&rank) {
            bail!("Refused: rank {rank} is out of range; use 1 to {last}.");
        }
        let state = match &changes.state {
            Some(StateChange::Done) if ask.state == AskState::Dropped => bail!(
                "Refused: ask {id} was dropped. Reopen it with kitchen ask update {id} --reopen before marking it done."
            ),
            Some(StateChange::Done) => Some(AskState::Done),
            Some(StateChange::Reopen) => Some(AskState::Open),
            Some(StateChange::Drop(reason)) => {
                nonblank(reason, "the drop reason")?;
                Some(AskState::Dropped)
            }
            None => None,
        }
        .filter(|state| *state != ask.state);

        let mut changed = false;
        if let Some(title) = title.filter(|t| *t != ask.title) {
            self.board.ask_mut(id).title = title.clone();
            self.board.note(Some(id), Event::AskRetitled { title });
            changed = true;
        }
        if moved || rank != ask.rank {
            self.board.unrank(id);
            self.board.rank_at(id, parent, rank);
            self.board.note(
                Some(id),
                if moved {
                    Event::AskMoved { parent }
                } else {
                    Event::AskRanked { rank }
                },
            );
            changed = true;
        }
        let explainer = changes
            .explainer
            .clone()
            .map(|link| link.map(|l| explainer_link(&l)).transpose())
            .transpose()?
            .filter(|link| link.is_some() || ask.explainer.is_some());
        if let Some(link) = explainer {
            self.board.ask_mut(id).explainer = link.clone().map(|link| Explainer {
                link,
                set_at: crate::pause::now(),
            });
            self.board.note(Some(id), Event::ExplainerSet { link });
            changed = true;
        }
        if let Some(state) = state {
            let reason = match &changes.state {
                Some(StateChange::Drop(reason)) => Some(reason.trim().to_owned()),
                _ => None,
            };
            if state != AskState::Open {
                let why = format!("ask {id} is {}", state.word());
                let open: Vec<_> = self
                    .board
                    .questions
                    .iter()
                    .filter(|q| q.ask == id && q.state == QuestionState::Open)
                    .map(|q| q.id)
                    .collect();
                for question in open {
                    self.withdraw_question(question, Some(&why))?;
                }
            }
            let a = self.board.ask_mut(id);
            a.state = state;
            a.reason = reason.clone();
            self.board.note(
                Some(id),
                match (state, reason) {
                    (AskState::Done, _) => Event::AskDone,
                    (AskState::Dropped, Some(reason)) => Event::AskDropped { reason },
                    _ => Event::AskReopened,
                },
            );
            changed = true;
        }
        if changed {
            self.board.ask_mut(id).updated_at = crate::pause::now();
        }
        Ok(())
    }

    /// Posts `text` in ask `id`'s thread. A head-chef message also queues it to the sous, and
    /// returns that ticket's ID.
    pub fn post(&mut self, id: AskId, from: Author, text: &str) -> Result<Option<String>> {
        self.board.ask(id)?;
        let text = nonblank(text, "the message")?;
        let ticket = (from == Author::HeadChef).then(|| self.queue_head_chef(id, &text));
        self.board.note(
            Some(id),
            Event::Message {
                from,
                text,
                ticket: ticket.clone(),
            },
        );
        Ok(ticket)
    }

    /// Asks the sous, as a head-chef message, to refresh ask `id`'s explainer. Returns the
    /// message's ticket.
    pub fn refresh_explainer(&mut self, id: AskId) -> Result<String> {
        let Some(explainer) = self.board.ask(id)?.explainer.clone() else {
            bail!(
                "Refused: ask {id} has no explainer to refresh. Ask the sous for one with kitchen ask message {id} \"TEXT\"."
            );
        };
        let text = format!(
            "Please refresh the explainer for this ask ({}), then attach it again with kitchen ask update {id} --explainer LINK.",
            explainer.link
        );
        Ok(self
            .post(id, Author::HeadChef, &text)?
            .expect("invariant: a head-chef message is sent as a ticket"))
    }

    fn queue_head_chef(&mut self, ask: AskId, text: &str) -> String {
        self.queue_ticket(Ticket {
            cook: "sous".into(),
            text: text.into(),
            ask: Some(ask),
            head_chef: true,
            ..Ticket::default()
        })
    }

    /// Files a question on open ask `ask`, with at least two options and a recommended one.
    pub fn file_question(
        &mut self,
        ask: AskId,
        text: &str,
        options: Vec<Choice>,
        recommend: usize,
    ) -> Result<QuestionId> {
        self.board.open_ask(ask)?;
        let text = nonblank(text, "the question")?;
        if options.len() < 2 {
            bail!(
                "Refused: a question needs at least two options; add --option LABEL REASON for each."
            );
        }
        let options = options
            .into_iter()
            .map(|c| {
                Ok(Choice {
                    label: nonblank(&c.label, "an option label")?,
                    reason: nonblank(&c.reason, "an option reason")?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        if !(1..=options.len()).contains(&recommend) {
            bail!(
                "Refused: --recommend {recommend} names no option; use 1 to {}.",
                options.len()
            );
        }
        let now = crate::pause::now();
        let id = QuestionId(self.board.last_question + 1);
        self.board.last_question = id.0;
        self.board.questions.push(Question {
            id,
            ask,
            text,
            options,
            recommend,
            state: QuestionState::Open,
            answer: None,
            reason: None,
            created_at: now,
            updated_at: now,
        });
        self.board
            .note(Some(ask), Event::QuestionFiled { question: id });
        Ok(id)
    }

    /// Records the head chef's answer to question `id`. A board answer also tells the sous, and
    /// returns that message's ticket. Giving the same answer again changes nothing and returns
    /// the first answer's ticket.
    pub fn answer_question(
        &mut self,
        id: QuestionId,
        reply: &Reply,
        via: Via,
    ) -> Result<Option<String>> {
        let q = self.board.question(id)?.clone();
        let (choice, text) = match reply {
            Reply::Choice(n) => {
                let choice = q.options.get(n.wrapping_sub(1)).with_context(|| {
                    format!(
                        "Refused: question {id} has no option {n}; use 1 to {}.",
                        q.options.len()
                    )
                })?;
                (Some(*n), choice.label.clone())
            }
            Reply::Text(text) => (None, nonblank(text, "the answer")?),
        };
        match (&q.state, &q.answer) {
            (QuestionState::Answered, Some(a)) if a.choice == choice && a.text == text => {
                return Ok(a.ticket.clone());
            }
            (QuestionState::Answered, Some(a)) => bail!(
                "Refused: question {id} was already answered ({}). File a new question if the decision changed.",
                a.text
            ),
            (QuestionState::Withdrawn, _) => bail!(
                "Refused: question {id} was withdrawn. File a new question on ask {} if it still needs a decision.",
                q.ask
            ),
            _ => {}
        }
        let now = crate::pause::now();
        let ticket = (via == Via::Board).then(|| {
            let said = match choice {
                Some(n) => format!("option {n}, {text}"),
                None => text.clone(),
            };
            self.queue_head_chef(
                q.ask,
                &format!("Answer to question {id} ({}): {said}", q.text),
            )
        });
        let question = self.board.question_mut(id);
        question.state = QuestionState::Answered;
        question.answer = Some(Answer {
            choice,
            text: text.clone(),
            via,
            at: now,
            ticket: ticket.clone(),
        });
        question.updated_at = now;
        self.board.note(
            Some(q.ask),
            Event::QuestionAnswered {
                question: id,
                answer: text,
                via,
                ticket: ticket.clone(),
            },
        );
        Ok(ticket)
    }

    /// Withdraws open question `id`, keeping its history. Withdrawing it again changes nothing.
    pub fn withdraw_question(&mut self, id: QuestionId, reason: Option<&str>) -> Result<()> {
        let q = self.board.question(id)?.clone();
        match q.state {
            QuestionState::Withdrawn => return Ok(()),
            QuestionState::Answered => bail!(
                "Refused: question {id} is already answered, so it can't be withdrawn. File a new question if the decision changed."
            ),
            QuestionState::Open => {}
        }
        let reason = reason
            .map(str::trim)
            .filter(|r| !r.is_empty())
            .map(String::from);
        let question = self.board.question_mut(id);
        question.state = QuestionState::Withdrawn;
        question.reason = reason.clone();
        question.updated_at = crate::pause::now();
        self.board.note(
            Some(q.ask),
            Event::QuestionWithdrawn {
                question: id,
                reason,
            },
        );
        Ok(())
    }

    /// Moves ticket `id` (a full ID or its short form) to open ask `ask`.
    pub fn relink_ticket(&mut self, id: &str, ask: AskId) -> Result<String> {
        self.board.open_ask(ask)?;
        let index = self
            .tickets
            .iter()
            .position(|t| t.id == id || crate::state::short(&t.id) == id);
        let Some(index) = index else {
            // A peer ticket's ID belongs to the kitchen that queued it.
            if let Some(sent) = self
                .board
                .outgoing
                .iter()
                .find(|o| crate::state::short(&o.ticket) == id || o.ticket == id)
            {
                bail!(
                    "Refused: ticket {id} is in kitchen {}, which you sent it to; here it is already linked to ask {}. Peer tickets and their answers are linked when they arrive, so there is nothing to relink.",
                    sent.kitchen,
                    sent.ask
                );
            }
            bail!(
                "unknown ticket {id}; run kitchen status --full for this kitchen's ticket IDs. A ticket you sent to another kitchen has its ID in that kitchen, not here."
            );
        };
        let ticket = self.tickets[index].id.clone();
        let from = self.tickets[index].ask;
        if from == Some(ask) {
            return Ok(ticket);
        }
        self.tickets[index].ask = Some(ask);
        let event = Event::TicketRelinked {
            ticket: crate::state::short(&ticket).into(),
            from,
            to: ask,
        };
        self.board.note(from, event.clone());
        self.board.note(Some(ask), event);
        Ok(ticket)
    }

    /// Records that this kitchen sent peer ticket `ticket` to `kitchen` for its ask `ask`.
    /// Recording the same ticket again changes nothing; one already linked to another ask stays
    /// there, and that ask is returned.
    pub fn sent_peer_ticket(
        &mut self,
        ask: AskId,
        ticket: &str,
        kitchen: &str,
        instance: &std::path::Path,
    ) -> Result<Option<AskId>> {
        self.board.ask(ask)?;
        if let Some(sent) = self.board.outgoing.iter().find(|o| o.ticket == ticket) {
            return Ok((sent.ask != ask).then_some(sent.ask));
        }
        self.board.outgoing.push(Outgoing {
            ticket: ticket.into(),
            kitchen: kitchen.into(),
            instance: Some(instance.into()),
            ask,
        });
        self.board.note(
            Some(ask),
            Event::PeerTicketSent {
                ticket: crate::state::short(ticket).into(),
                kitchen: kitchen.into(),
            },
        );
        Ok(None)
    }

    /// Records that this kitchen answered peer ticket `original`, which it received, with
    /// `ticket` queued in `kitchen`. The answer shows in the thread of the ask made for the
    /// original; recording it again changes nothing.
    pub fn sent_answer(&mut self, original: &str, ticket: &str, kitchen: &str) {
        let ask = self
            .tickets
            .iter()
            .find(|t| {
                t.origin.is_some() && (t.id == original || crate::state::short(&t.id) == original)
            })
            .and_then(|t| t.ask);
        let event = Event::AnswerSent {
            ticket: crate::state::short(ticket).into(),
            kitchen: kitchen.into(),
            answer_to: crate::state::short(original).into(),
        };
        if ask.is_some() && !self.board.entries.iter().any(|e| e.event == event) {
            self.board.note(ask, event);
        }
    }

    /// The ask of the peer ticket `ticket` this kitchen sent to the kitchen at `from`, which is
    /// now replying to it.
    pub fn reply_ask(&self, ticket: &str, from: &std::path::Path) -> Option<AskId> {
        self.board
            .outgoing
            .iter()
            .find(|o| {
                (o.ticket == ticket || crate::state::short(&o.ticket) == ticket)
                    && o.instance.as_deref().is_none_or(|sent_to| sent_to == from)
            })
            .map(|o| o.ask)
    }
}

/// Which asks a listing shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum AskFilter {
    #[default]
    Open,
    Done,
    Dropped,
    All,
}

/// Which questions a listing shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum QuestionFilter {
    #[default]
    Open,
    Answered,
    Withdrawn,
    All,
}

/// How far a head-chef message has got to the sous, from the ticket that carries it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Delivery {
    Queued,
    /// Being handed to the sous's inbox, or handed over and not yet confirmed.
    Sent,
    /// The sous's prompt named it.
    Delivered,
    /// The send failed, or a restart found it unconfirmed; it was not resent.
    Uncertain,
}
impl Delivery {
    fn of(ticket: &Ticket) -> Delivery {
        match ticket.status.as_str() {
            "queued" => Delivery::Queued,
            "delivering" | "delivered" => Delivery::Sent,
            "completed" => Delivery::Delivered,
            _ => Delivery::Uncertain,
        }
    }
}

/// An ask as listings show it, with what is derived from its questions and thread.
#[derive(Debug, Serialize)]
pub struct AskView<'a> {
    #[serde(flatten)]
    pub ask: &'a Ask,
    /// Levels below the top of the tree.
    pub depth: usize,
    /// The head chef has an open question on it.
    pub waiting: bool,
    /// The head chef's latest message in its thread has no sous reply after it.
    pub owed: bool,
    /// Its questions still waiting for an answer; answered and withdrawn ones are in its thread.
    pub open_questions: Vec<QuestionId>,
    pub tickets: Vec<&'a str>,
}

#[derive(Debug, Serialize)]
pub struct EntryView<'a> {
    #[serde(flatten)]
    pub entry: &'a Entry,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivery: Option<Delivery>,
}

/// What ask views derive from the rest of state, gathered in one pass over it, so listing
/// every ask doesn't rescan questions, entries and tickets once per ask.
struct Index<'a> {
    asks: HashMap<AskId, &'a Ask>,
    /// Each parent's children in rank order; `None` holds the top level.
    children: HashMap<Option<AskId>, Vec<&'a Ask>>,
    open_questions: HashMap<AskId, Vec<QuestionId>>,
    /// Where each author's latest message in each thread sits among the entries.
    last_message: HashMap<(AskId, Author), usize>,
    /// Each ask's work tickets, head-chef messages left out.
    work: HashMap<AskId, Vec<&'a str>>,
}
impl<'a> Index<'a> {
    fn new(state: &'a State) -> Self {
        let board = &state.board;
        let mut children: HashMap<Option<AskId>, Vec<&Ask>> = HashMap::new();
        for ask in &board.asks {
            children.entry(ask.parent).or_default().push(ask);
        }
        for siblings in children.values_mut() {
            siblings.sort_by_key(|a| a.rank);
        }
        let mut open_questions: HashMap<AskId, Vec<QuestionId>> = HashMap::new();
        for q in board
            .questions
            .iter()
            .filter(|q| q.state == QuestionState::Open)
        {
            open_questions.entry(q.ask).or_default().push(q.id);
        }
        let mut last_message = HashMap::new();
        for (n, entry) in board.entries.iter().enumerate() {
            if let Event::Message { from, .. } = &entry.event {
                last_message.insert((entry.ask, *from), n);
            }
        }
        let mut work: HashMap<AskId, Vec<&str>> = HashMap::new();
        for t in state.tickets.iter().filter(|t| !t.head_chef) {
            if let Some(ask) = t.ask {
                work.entry(ask).or_default().push(&t.id);
            }
        }
        Index {
            asks: board.asks.iter().map(|a| (a.id, a)).collect(),
            children,
            open_questions,
            last_message,
            work,
        }
    }
    fn children(&self, parent: Option<AskId>) -> &[&'a Ask] {
        self.children.get(&parent).map_or(&[], Vec::as_slice)
    }
    fn ask(&self, id: AskId) -> Result<&'a Ask> {
        self.asks.get(&id).copied().with_context(|| {
            format!("unknown ask {id}; run kitchen ask list --state all for every ask's ID")
        })
    }
    fn view(&self, id: AskId) -> Result<AskView<'a>> {
        let ask = self.ask(id)?;
        let mut depth = 0;
        let mut parent = ask.parent;
        while let Some(p) = parent {
            depth += 1;
            parent = self.ask(p)?.parent;
        }
        let open_questions = self.open_questions.get(&id).cloned().unwrap_or_default();
        let last_from = |author| self.last_message.get(&(id, author));
        Ok(AskView {
            ask,
            depth,
            waiting: !open_questions.is_empty(),
            owed: last_from(Author::HeadChef) > last_from(Author::Sous),
            open_questions,
            tickets: self.work.get(&id).cloned().unwrap_or_default(),
        })
    }
}

/// Everything a live board shows, sent to each subscriber after every saved change. `revision`
/// counts this supervisor's changes; a subscriber may skip revisions and restarts from a fresh
/// snapshot when it reconnects.
#[derive(Debug, Serialize)]
pub struct Snapshot<'a> {
    pub revision: u64,
    /// The board's history ID; a new one means every ID the viewer holds names something else.
    pub history: &'a str,
    /// Every ask in tree order, dropped and done included.
    pub asks: Vec<AskView<'a>>,
    pub questions: Vec<&'a Question>,
    /// Every ask's thread entries, oldest first.
    pub entries: Vec<EntryView<'a>>,
    pub agents: Vec<AgentView<'a>>,
    pub tickets: Vec<&'a Ticket>,
    /// Reports the sous hasn't acknowledged.
    pub reports: Vec<serde_json::Value>,
}

#[derive(Debug, Serialize)]
pub struct AgentView<'a> {
    pub name: &'a str,
    pub role: &'a str,
    /// `unknown` until the supervisor's first liveness check of this process.
    pub state: &'static str,
    /// Whether the last liveness check found the process running; null before the first.
    pub alive: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocked: Option<&'a str>,
}

impl State {
    pub fn ask_view(&self, id: AskId) -> Result<AskView<'_>> {
        Index::new(self).view(id)
    }

    /// Asks in tree order: each ask, then its children by rank.
    pub fn ask_views(&self, filter: AskFilter) -> Result<Vec<AskView<'_>>> {
        let index = Index::new(self);
        let mut views = Vec::new();
        let mut stack: Vec<&Ask> = index.children(None).iter().rev().copied().collect();
        while let Some(ask) = stack.pop() {
            let shown = match filter {
                AskFilter::All => true,
                AskFilter::Open => ask.state == AskState::Open,
                AskFilter::Done => ask.state == AskState::Done,
                AskFilter::Dropped => ask.state == AskState::Dropped,
            };
            if shown {
                views.push(index.view(ask.id)?);
            }
            stack.extend(index.children(Some(ask.id)).iter().rev());
        }
        Ok(views)
    }

    /// Ask `id`'s thread, oldest first, with each message's delivery.
    pub fn thread(&self, id: AskId) -> Result<Vec<EntryView<'_>>> {
        self.board.ask(id)?;
        Ok(self.entry_views(Some(id)))
    }

    /// Thread entries of ask `ask`, or of every ask, oldest first.
    fn entry_views(&self, ask: Option<AskId>) -> Vec<EntryView<'_>> {
        let tickets: HashMap<&str, &Ticket> =
            self.tickets.iter().map(|t| (t.id.as_str(), t)).collect();
        self.board
            .entries
            .iter()
            .filter(|e| ask.is_none_or(|id| e.ask == id))
            .map(|entry| EntryView {
                entry,
                delivery: match &entry.event {
                    Event::Message { ticket, .. } | Event::QuestionAnswered { ticket, .. } => {
                        ticket
                            .as_deref()
                            .and_then(|id| tickets.get(id))
                            .map(|t| Delivery::of(t))
                    }
                    _ => None,
                },
            })
            .collect()
    }

    /// The whole board as one subscriber message: every ask, question and thread entry, and
    /// the work and reports beside them.
    pub fn snapshot(
        &self,
        revision: u64,
        liveness: &BTreeMap<String, bool>,
    ) -> Result<Snapshot<'_>> {
        Ok(Snapshot {
            revision,
            history: &self.board.history,
            asks: self.ask_views(AskFilter::All)?,
            questions: self.question_views(None, QuestionFilter::All)?,
            entries: self.entry_views(None),
            agents: self
                .agents
                .values()
                .map(|a| {
                    // Liveness as the supervisor's last check found it; snapshots are built on
                    // every change, too often to ask the session host each time.
                    let alive = liveness.get(&a.name).copied();
                    let starting = matches!(a.handle, crate::session::Handle::Starting);
                    AgentView {
                        name: &a.name,
                        role: &a.role,
                        state: match alive {
                            _ if starting => a.state(true),
                            Some(alive) => a.state(alive),
                            None => "unknown",
                        },
                        alive,
                        active: a.active.as_deref(),
                        blocked: a.blocked.as_ref().map(|b| b.reason.as_str()),
                    }
                })
                .collect(),
            tickets: self.tickets.iter().collect(),
            reports: self
                .reports
                .iter()
                .filter(|r| !r.acknowledged)
                .map(|r| r.public(&self.reports, true))
                .collect(),
        })
    }

    pub fn question_views(
        &self,
        ask: Option<AskId>,
        filter: QuestionFilter,
    ) -> Result<Vec<&Question>> {
        if let Some(ask) = ask {
            self.board.ask(ask)?;
        }
        Ok(self
            .board
            .questions
            .iter()
            .filter(|q| ask.is_none_or(|a| q.ask == a))
            .filter(|q| match filter {
                QuestionFilter::All => true,
                QuestionFilter::Open => q.state == QuestionState::Open,
                QuestionFilter::Answered => q.state == QuestionState::Answered,
                QuestionFilter::Withdrawn => q.state == QuestionState::Withdrawn,
            })
            .collect())
    }
}

#[cfg(test)]
mod tests;
