//! The digest: the board as plain text for the sous's catch-up read and for pipes, and its JSON
//! form. Both come from one [`Digest`], so they hold the same data in the same order, and the
//! live board words owed items with the same [`owed_text`].

use super::model::{AskRow, Item, Model, Owed, OwedKind, age, first_line};
use crate::board::{AskId, Delivery, Event, Question};
use serde::Serialize;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// How many finished tickets the digest lists.
const DONE_SHOWN: usize = 8;
/// The widest a ticket's summary gets.
const SUMMARY: usize = 72;

#[derive(Debug, Serialize)]
pub struct Digest<'a> {
    pub revision: u64,
    /// When the digest was made, for ages; not part of the JSON form.
    #[serde(skip)]
    now: u64,
    /// Open questions, in ask tree order.
    pub waiting: Vec<&'a Question>,
    pub owed: Vec<OwedLine>,
    /// Cook tickets being worked on, then queued ones.
    pub cooks: Vec<Work<'a>>,
    /// The newest finished cook tickets, newest first.
    pub done: Vec<Work<'a>>,
    /// Open and done asks in tree order; dropped ones are only counted.
    pub asks: Vec<&'a AskRow>,
    pub dropped: usize,
}

#[derive(Debug, Serialize)]
pub struct OwedLine {
    pub ask: Option<AskId>,
    pub kind: OwedWhat,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cook: Option<String>,
    /// The unread report.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report: Option<String>,
    /// The cook's ticket, or the ticket carrying a head-chef message to the sous.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ticket: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivery: Option<Delivery>,
    /// When the report arrived or the message was sent, as Unix seconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<u64>,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OwedWhat {
    /// A cook is blocked and waits for the sous.
    Blocked,
    /// A report the sous hasn't read.
    Unread,
    /// A head-chef message or board answer that hasn't reached the sous.
    Undelivered,
    /// A delivered head-chef message the sous hasn't replied to.
    Unanswered,
}

impl OwedLine {
    fn new(model: &Model, owed: &Owed, now: u64) -> OwedLine {
        let mut line = OwedLine {
            ask: owed.ask,
            kind: match owed.kind {
                OwedKind::Blocked { .. } => OwedWhat::Blocked,
                OwedKind::Unread { .. } => OwedWhat::Unread,
                OwedKind::Undelivered(_) => OwedWhat::Undelivered,
                OwedKind::Unanswered => OwedWhat::Unanswered,
            },
            cook: None,
            report: None,
            ticket: None,
            delivery: None,
            at: None,
            text: owed_text(model, owed, now),
        };
        match &owed.item {
            Item::Cook(name) => {
                line.cook = Some(name.clone());
                line.ticket = model.agent(name).and_then(|a| a.active.clone());
            }
            Item::Report(id) => {
                let report = model.report(id);
                line.report = Some(id.clone());
                line.cook = report.map(|r| r.cook.clone());
                line.ticket = report.and_then(|r| r.ticket.clone());
                line.at = report.and_then(|r| r.received_at);
            }
            Item::Entry(index) => {
                let row = model.entries.get(*index);
                line.delivery = row.and_then(|row| row.delivery);
                line.at = row.map(|row| row.entry.at);
                line.ticket = row.and_then(|row| match &row.entry.event {
                    Event::Message { ticket, .. } | Event::QuestionAnswered { ticket, .. } => {
                        ticket.clone()
                    }
                    _ => None,
                });
            }
            _ => {}
        }
        line
    }
}

#[derive(Debug, Serialize)]
pub struct Work<'a> {
    pub ticket: &'a str,
    pub cook: &'a str,
    pub ask: Option<AskId>,
    /// `working` or `queued`, or a finished ticket's outcome.
    pub status: &'a str,
    /// When it started, was queued, or finished, as Unix seconds; older tickets have none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub since: Option<u64>,
    /// The ticket's first line, cut to `SUMMARY` columns; the whole text is in the thread.
    pub summary: String,
}

impl<'a> Digest<'a> {
    pub fn new(model: &'a Model, now: u64) -> Digest<'a> {
        let work = |id: &String| {
            let t = model
                .ticket(id)
                .expect("invariant: derived lists name tickets in the model");
            let (status, since) = match t.status.as_str() {
                "queued" => ("queued", t.queued_at),
                "delivering" | "delivered" => ("working", t.started_at),
                outcome => (outcome, t.finished_at),
            };
            Work {
                ticket: crate::state::short(&t.id),
                cook: &t.cook,
                ask: t.ask,
                status,
                since,
                summary: super::widgets::truncate(first_line(&t.text), SUMMARY),
            }
        };
        Digest {
            revision: model.revision,
            now,
            waiting: model
                .waiting
                .iter()
                .filter_map(|id| model.question(*id))
                .collect(),
            owed: model
                .owed
                .iter()
                .map(|owed| OwedLine::new(model, owed, now))
                .collect(),
            cooks: model
                .working
                .iter()
                .chain(&model.queued)
                .map(work)
                .collect(),
            done: model.done.iter().take(DONE_SHOWN).map(work).collect(),
            asks: model.shown_asks().collect(),
            dropped: model.asks.len() - model.shown_asks().count(),
        }
    }

    /// The digest as text wrapped to `width` columns.
    pub fn text(&self, width: usize) -> String {
        let mut out = Out::new(width);
        out.line(0, &format!("Kitchen board, revision {}", self.revision));

        out.section("Waiting on the head chef");
        for q in &self.waiting {
            out.line(2, &format!("{} [{}] {}", q.id, q.ask, first_line(&q.text)));
            for (n, choice) in q.options.iter().enumerate() {
                let recommended = if n + 1 == q.recommend {
                    " (recommended)"
                } else {
                    ""
                };
                out.line(
                    5,
                    &format!(
                        "{}. {}: {}{recommended}",
                        n + 1,
                        choice.label,
                        choice.reason
                    ),
                );
            }
        }
        out.none(self.waiting.is_empty());

        out.section("Owed by the sous");
        for owed in &self.owed {
            let id = owed.report.as_deref().or(owed.ticket.as_deref());
            let id = id.map(|id| format!("{} ", crate::state::short(id)));
            out.line(
                2,
                &format!("{} {}{}", tag(owed.ask), id.unwrap_or_default(), owed.text),
            );
        }
        out.none(self.owed.is_empty());

        out.section("Cooks");
        for w in &self.cooks {
            out.line(2, &w.text(self.now));
        }
        out.none(self.cooks.is_empty());

        out.section("Done");
        for w in &self.done {
            out.line(2, &w.text(self.now));
        }
        out.none(self.done.is_empty());

        out.section("Asks");
        for a in &self.asks {
            let mut line = format!("{} {}", a.ask.id, a.ask.title);
            if a.ask.state == crate::board::AskState::Done {
                line.push_str(" (done)");
            }
            if let crate::board::Source::Kitchen(kitchen) = &a.ask.source {
                line.push_str(&format!(", from {kitchen}"));
            }
            out.line(2 + 2 * a.depth, &line);
        }
        out.none(self.asks.is_empty());
        if self.dropped > 0 {
            let s = if self.dropped == 1 { "" } else { "s" };
            out.line(2, &format!("({} dropped ask{s} folded away)", self.dropped));
        }
        out.text
    }
}

impl Work<'_> {
    fn text(&self, now: u64) -> String {
        let when = self.since.map(|t| format!(" {}", age(now, t)));
        format!(
            "{} {}{} {} {} {}",
            self.cook,
            self.status,
            when.unwrap_or_default(),
            tag(self.ask),
            self.ticket,
            self.summary
        )
    }
}

/// An ask as every row names it: `[A3]`, or `[unlinked]` for a ticket from before the board.
pub fn tag(ask: Option<AskId>) -> String {
    match ask {
        Some(ask) => format!("[{ask}]"),
        None => "[unlinked]".into(),
    }
}

/// What the sous owes, in one sentence.
pub fn owed_text(model: &Model, owed: &Owed, now: u64) -> String {
    let entry = match &owed.item {
        Item::Entry(index) => model.entries.get(*index),
        _ => None,
    };
    let what = match entry.map(|row| &row.entry.event) {
        Some(Event::QuestionAnswered { question, .. }) => {
            format!("The head chef's answer to {question}")
        }
        _ => "A head-chef message".into(),
    };
    let when = entry.map(|row| age(now, row.entry.at)).unwrap_or_default();
    match &owed.kind {
        OwedKind::Blocked { cook, reason } => format!("{cook} is blocked: {}", first_line(reason)),
        OwedKind::Unread { cook, outcome } => format!("{cook}'s report ({outcome}) is unread"),
        OwedKind::Undelivered(Delivery::Queued) => {
            format!("{what} is queued for the sous ({when})")
        }
        OwedKind::Undelivered(Delivery::Uncertain) => {
            format!("{what} may not have reached the sous; it was not resent ({when})")
        }
        OwedKind::Undelivered(_) => format!("{what} is waiting in the sous's inbox ({when})"),
        OwedKind::Unanswered => {
            let text = match entry.map(|row| &row.entry.event) {
                Some(Event::Message { text, .. }) => first_line(text),
                _ => "",
            };
            format!("No reply yet to \"{text}\" ({when})")
        }
    }
}

/// Text being wrapped to a width, each line with its own indent.
struct Out {
    width: usize,
    text: String,
}
impl Out {
    fn new(width: usize) -> Out {
        Out {
            width,
            text: String::new(),
        }
    }
    fn section(&mut self, title: &str) {
        self.text.push('\n');
        self.line(0, title);
    }
    fn none(&mut self, empty: bool) {
        if empty {
            self.line(2, "none");
        }
    }
    /// Adds `text` at `indent`, wrapping continuation lines two columns further in.
    fn line(&mut self, indent: usize, text: &str) {
        for (n, line) in wrap(text, self.width, indent, indent + 2)
            .iter()
            .enumerate()
        {
            let pad = if n == 0 { indent } else { indent + 2 };
            self.text.push_str(&" ".repeat(pad));
            self.text.push_str(line);
            self.text.push('\n');
        }
    }
}

/// Word-wraps one paragraph (newlines become spaces) into lines that fit `width` after their
/// indent; a word longer than a line is split.
pub fn wrap(text: &str, width: usize, first: usize, rest: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    let room = |lines: &Vec<String>| {
        width
            .saturating_sub(if lines.is_empty() { first } else { rest })
            .max(1)
    };
    for word in text.split_whitespace() {
        let fits = |line: &str, lines: &Vec<String>| {
            line.width() + usize::from(!line.is_empty()) + word.width() <= room(lines)
        };
        if !line.is_empty() && !fits(&line, &lines) {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        for c in word.chars() {
            if line.width() + c.width().unwrap_or(0) > room(&lines) {
                lines.push(std::mem::take(&mut line));
            }
            line.push(c);
        }
    }
    if !line.is_empty() || lines.is_empty() {
        lines.push(line);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::super::model::tests::{model, state};
    use super::*;

    #[test]
    fn the_digest_fits_sixty_columns_and_names_every_rows_ask() {
        let state = state();
        let model = model(&state);
        let text = Digest::new(&model, crate::pause::now()).text(60);
        for line in text.lines() {
            assert!(line.width() <= 60, "too wide: {line:?}");
        }
        let text = super::super::model::tests::mask_ids(&text);
        for want in [
            "Waiting on the head chef",
            "Q1 [A1] Ship today, or wait for review?",
            "1. Ship today: users are locked out (recommended)",
            "[A2] #id eng's report (completed) is unread",
            "[A2] #id No reply yet to \"Then fix it\"",
            "[A1] #id A head-chef message is queued for the sous",
            "qa queued now [A1] #id Check the fix",
            "eng completed now [A2] #id Write a failing test",
            "A1 Fix the login bug",
            "    A2 Add a test",
            "(1 dropped ask folded away)",
        ] {
            assert!(text.contains(want), "missing {want:?} in\n{text}");
        }
        assert!(!text.contains("Old idea"));
    }

    #[test]
    fn the_digest_lists_a_question_by_its_first_line_and_json_keeps_it_whole() {
        let mut state = state();
        state.board.questions[0].text = "Ship today?\nThe fix touches sessions.".into();
        let model = model(&state);
        let text = Digest::new(&model, 0).text(80);
        assert!(text.contains("Q1 [A1] Ship today?\n"), "{text}");
        assert!(!text.contains("touches sessions."), "{text}");
        let json = serde_json::to_value(Digest::new(&model, 0)).unwrap();
        assert_eq!(
            json["waiting"][0]["text"],
            "Ship today?\nThe fix touches sessions."
        );
    }

    #[test]
    fn json_holds_the_digests_sections_in_the_same_order() {
        let state = state();
        let model = model(&state);
        let json = serde_json::to_value(Digest::new(&model, 0)).unwrap();
        assert_eq!(json["waiting"][0]["id"], "Q1");
        assert_eq!(json["owed"][0]["ask"], "A2");
        let unread = &json["owed"][0];
        assert_eq!(
            (&unread["kind"], &unread["cook"], &unread["ticket"]),
            (
                &serde_json::json!("unread"),
                &serde_json::json!("eng"),
                &json["done"][0]["ticket"]
            )
        );
        assert!(
            unread["report"].is_string() && unread["at"].is_u64(),
            "{unread}"
        );
        let unanswered = &json["owed"][1];
        assert_eq!(unanswered["kind"], "unanswered");
        assert_eq!(unanswered["delivery"], "delivered");
        assert!(
            unanswered["ticket"].is_string() && unanswered["at"].is_u64(),
            "{unanswered}"
        );
        let queued = &json["owed"][2];
        assert_eq!(
            (&queued["kind"], &queued["delivery"]),
            (
                &serde_json::json!("undelivered"),
                &serde_json::json!("queued")
            )
        );
        assert!(
            queued["text"]
                .as_str()
                .unwrap()
                .contains("queued for the sous")
        );
        assert_eq!(json["cooks"][0]["status"], "queued");
        assert_eq!(json["done"][0]["cook"], "eng");
        assert_eq!(json["asks"][1]["depth"], 1);
        assert_eq!(json["dropped"], 1);
    }

    #[test]
    fn wrapping_keeps_words_and_splits_only_overlong_ones() {
        assert_eq!(
            wrap("one two three four", 14, 2, 5),
            vec!["one two", "three", "four"]
        );
        assert_eq!(
            wrap(&"x".repeat(25), 12, 0, 0),
            vec!["x".repeat(12), "x".repeat(12), "x".into()]
        );
        assert_eq!(wrap("", 20, 0, 0), vec![String::new()]);
    }
}
