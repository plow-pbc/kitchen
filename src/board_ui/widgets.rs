//! Drawing pieces every layout may reuse: the state colours, one-line rows that fit any width,
//! a selection that survives snapshots, one-line wording for thread entries, the thread itself
//! and a short card for any item. Colour marks state only: yellow waits on you, magenta waits on
//! the sous, cyan is working, green is done, red failed.

use super::{
    Context,
    digest::{owed_text, tag},
    model::{EntryRow, Item, Model, age, first_line},
};
use crate::board::{
    AskId, AskState, Author, Delivery, Event, Question, QuestionState, Source, Via,
};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub const YOU: Style = Style::new().fg(Color::Yellow);
pub const SOUS: Style = Style::new().fg(Color::Magenta);
pub const WORKING: Style = Style::new().fg(Color::Cyan);
pub const DONE: Style = Style::new().fg(Color::Green);
pub const STALE: Style = Style::new().fg(Color::Red);
/// A finished ticket that failed or was interrupted.
pub const PROBLEM: Style = Style::new().fg(Color::Red);
pub const DIM: Style = Style::new().fg(Color::DarkGray);
pub const BOLD: Style = Style::new().add_modifier(Modifier::BOLD);
/// The background of the selected row.
pub const SELECTED: Style = Style::new().bg(Color::Indexed(236));

pub use super::digest::tag as ask_tag;

/// A selected item that stays selected across snapshots, and falls back to the row where it was
/// when its item goes away.
#[derive(Debug, Default)]
pub struct Cursor {
    selected: Option<Item>,
    index: usize,
    /// The selected item's ask, as `follow` last saw it.
    ask: Option<AskId>,
}
impl Cursor {
    /// Keeps the selection on its ask when a snapshot has taken its item away: on the ask's
    /// own row, else the ask's row nearest where it was. With nothing of that ask in `rows`,
    /// the selection falls to the row where it was.
    pub fn follow(&mut self, rows: &[Item], model: &Model) {
        let found = self
            .selected
            .as_ref()
            .is_some_and(|item| rows.contains(item));
        if let (false, Some(ask)) = (found, self.ask) {
            let near = |i: &usize| i.abs_diff(self.index);
            let index = rows.iter().position(|r| *r == Item::Ask(ask)).or_else(|| {
                (0..rows.len())
                    .filter(|i| model.ask_of(&rows[*i]) == Some(ask))
                    .min_by_key(near)
            });
            if let Some(index) = index {
                self.select(rows, index);
            }
        }
        self.ask = self.selected(rows).and_then(|item| model.ask_of(&item));
    }
    /// The selected row among `rows`, after a snapshot may have moved or removed it.
    pub fn resolve(&mut self, rows: &[Item]) -> Option<usize> {
        if rows.is_empty() {
            return None;
        }
        let index = self
            .selected
            .as_ref()
            .and_then(|item| rows.iter().position(|r| r == item))
            .unwrap_or(self.index.min(rows.len() - 1));
        self.select(rows, index);
        Some(index)
    }
    pub fn selected(&mut self, rows: &[Item]) -> Option<Item> {
        self.resolve(rows).map(|i| rows[i].clone())
    }
    /// Moves `delta` rows, stopping at either end.
    pub fn step(&mut self, rows: &[Item], delta: isize) {
        if let Some(index) = self.resolve(rows) {
            let index = index.saturating_add_signed(delta).min(rows.len() - 1);
            self.select(rows, index);
        }
    }
    pub fn select(&mut self, rows: &[Item], index: usize) {
        self.index = index;
        self.selected = rows.get(index).cloned();
    }
}

/// `text` cut to `width` columns, ending in `…` when cut.
pub fn truncate(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_owned();
    }
    let mut out = String::new();
    for c in text.chars() {
        if out.width() + c.width().unwrap_or(0) + 1 > width {
            break;
        }
        out.push(c);
    }
    out.push('…');
    out
}

/// One row exactly `width` columns wide: a selection marker, `left` cut to fit, and `right`
/// against the right edge when there is room for it.
pub fn row(
    selected: bool,
    left: Vec<Span<'static>>,
    right: Option<Span<'static>>,
    width: usize,
) -> Line<'static> {
    let mut spans = vec![Span::raw(if selected { "› " } else { "  " })];
    let right = right.filter(|r| r.content.width() + 12 < width);
    let right_width = right.as_ref().map_or(0, |r| r.content.width() + 1);
    let mut room = width.saturating_sub(2 + right_width);
    for span in left {
        if room == 0 {
            break;
        }
        let text = truncate(&span.content, room);
        room -= text.width();
        spans.push(Span::styled(text, span.style));
    }
    if let Some(right) = right {
        spans.push(Span::raw(" ".repeat(room + 1)));
        spans.push(right);
    }
    let line = Line::from(spans);
    if selected { line.style(SELECTED) } else { line }
}

/// Draws `lines` into `area`, scrolled so line `keep` is visible.
pub fn scrolled(frame: &mut Frame, area: Rect, lines: Vec<Line<'static>>, keep: usize) {
    let height = usize::from(area.height);
    let skip = (keep + 1).saturating_sub(height);
    let lines: Vec<_> = lines.into_iter().skip(skip).take(height).collect();
    frame.render_widget(Paragraph::new(lines), area);
}

/// The colour of a finished ticket's outcome: done, a problem, the sous's to act on (a cook
/// that stopped blocked), or quiet (paused, and anything else).
pub fn outcome_style(outcome: &str) -> Style {
    match outcome {
        "completed" => DONE,
        "failed" | "interrupted" => PROBLEM,
        "blocked" => SOUS,
        _ => DIM,
    }
}

/// A head-chef message's delivery as a word and its colour.
pub fn delivery(delivery: Delivery) -> Span<'static> {
    match delivery {
        Delivery::Queued => Span::styled("queued", SOUS),
        Delivery::Sent => Span::styled("sent", SOUS),
        Delivery::Delivered => Span::styled("delivered", DONE),
        Delivery::Uncertain => Span::styled("uncertain", STALE),
    }
}

/// One thread entry in a few words.
pub fn entry_text(model: &Model, row: &EntryRow) -> String {
    let ticket = |id: &str| {
        model
            .ticket(id)
            .map(|t| format!("{} {}", crate::state::short(id), first_line(&t.text)))
            .unwrap_or_else(|| format!("ticket {}", crate::state::short(id)))
    };
    let question = |id| {
        model
            .question(id)
            .map(|q| first_line(&q.text).to_owned())
            .unwrap_or_default()
    };
    match &row.entry.event {
        Event::Message {
            from: Author::HeadChef,
            text,
            ..
        } => format!("You: {}", first_line(text)),
        Event::Message {
            from: Author::Sous,
            text,
            ..
        } => format!("Sous: {}", first_line(text)),
        Event::AskCreated {
            source: Source::Kitchen(kitchen),
            ..
        } => format!("Asked by {kitchen}"),
        Event::AskCreated { .. } => "Ask recorded".into(),
        Event::AskRetitled { title } => format!("Renamed: {title}"),
        Event::AskMoved {
            parent: Some(parent),
        } => format!("Moved under {parent}"),
        Event::AskMoved { parent: None } => "Moved to the top level".into(),
        Event::AskRanked { rank } => format!("Moved to position {rank}"),
        Event::AskDone => "Done".into(),
        Event::AskDropped { reason } => format!("Dropped: {reason}"),
        Event::AskReopened => "Reopened".into(),
        Event::ExplainerSet { link: Some(link) } => format!("Explainer: {link}"),
        Event::ExplainerSet { link: None } => "Explainer removed".into(),
        Event::TicketQueued { ticket: id, cook } => format!("{cook} queued: {}", ticket(id)),
        Event::TicketStarted { ticket: id, cook } => format!("{cook} started: {}", ticket(id)),
        Event::TicketFinished {
            ticket: id,
            cook,
            outcome,
            ..
        } => {
            format!("{cook} finished ({outcome}): {}", ticket(id))
        }
        Event::ReportArrived {
            ticket: id,
            cook,
            interim: true,
            ..
        } => format!("{cook} reported (mid-ticket): {}", ticket(id)),
        Event::ReportArrived {
            ticket: id, cook, ..
        } => {
            format!("{cook} reported on: {}", ticket(id))
        }
        Event::TicketRelinked {
            ticket: id,
            from,
            to,
        } => match from {
            Some(from) => format!("Ticket {id} moved from {from} to {to}"),
            None => format!("Ticket {id} linked to {to}"),
        },
        Event::PeerTicketSent { kitchen, .. } => format!("Sent to {kitchen}"),
        Event::AnswerSent { kitchen, .. } => format!("Answer sent to {kitchen}"),
        Event::QuestionFiled { question: id } => format!("{id} asked: {}", question(*id)),
        Event::QuestionAnswered {
            question: id,
            answer,
            via,
            ..
        } => {
            let place = if *via == Via::Board {
                "on the board"
            } else {
                "in chat"
            };
            format!("{id} answered {place}: {answer}")
        }
        Event::QuestionWithdrawn {
            question: id,
            reason,
        } => match reason {
            Some(reason) => format!("{id} withdrawn: {reason}"),
            None => format!("{id} withdrawn"),
        },
    }
}

/// Positions of `ask`'s thread entries, oldest first: the rows a thread cursor moves over.
pub fn thread_rows(model: &Model, ask: AskId) -> Vec<Item> {
    model.thread(ask).map(|(i, _)| Item::Entry(i)).collect()
}

/// Draws `ask`'s thread into `area`: a title, then one row per entry, `selected` highlighted
/// and kept in view. With none selected, as when the thread is only shown beside something
/// else, the newest entries stay in view.
pub fn draw_thread(
    frame: &mut Frame,
    area: Rect,
    cx: &Context,
    ask: AskId,
    selected: Option<usize>,
) {
    let width = usize::from(area.width);
    let mut lines = Vec::new();
    if let Some(a) = cx.model.ask(ask) {
        lines.push(Line::from(Span::styled(
            truncate(&format!("{ask} {}", a.ask.title), width),
            BOLD,
        )));
        let state = match a.ask.state {
            AskState::Open => "open",
            AskState::Done => "done",
            AskState::Dropped => "dropped",
        };
        let mut about = vec![state.to_owned()];
        if let Source::Kitchen(kitchen) = &a.ask.source {
            about.push(format!("from {kitchen}"));
        }
        about.extend(explainer_age(cx, ask));
        lines.push(Line::from(Span::styled(
            truncate(&about.join(" · "), width),
            DIM,
        )));
        lines.push(Line::default());
    }
    let mut keep = 0;
    for (index, row) in cx.model.thread(ask) {
        let chosen = selected == Some(index);
        if chosen {
            keep = lines.len();
        }
        let style = match &row.entry.event {
            Event::Message {
                from: Author::HeadChef,
                ..
            } => Style::new(),
            Event::Message { .. } => SOUS,
            Event::QuestionFiled { question } if is_open(cx.model, *question) => YOU,
            _ => DIM,
        };
        let left = vec![
            Span::styled(format!("{:>4} ", age(cx.now, row.entry.at)), DIM),
            Span::styled(entry_text(cx.model, row), style),
        ];
        lines.push(self::row(chosen, left, row.delivery.map(delivery), width));
    }
    if cx.model.thread(ask).next().is_none() {
        lines.push(Line::from(Span::styled("  nothing yet", DIM)));
    }
    if selected.is_none() {
        keep = lines.len().saturating_sub(1);
    }
    scrolled(frame, area, lines, keep);
}

fn is_open(model: &Model, id: crate::board::QuestionId) -> bool {
    model
        .question(id)
        .is_some_and(|q| q.state == QuestionState::Open)
}

/// That `ask` has an explainer and how old it is, such as `explainer 3h old`.
pub fn explainer_age(cx: &Context, ask: AskId) -> Option<String> {
    let explainer = cx.model.ask(ask)?.ask.explainer.as_ref()?;
    Some(match age(cx.now, explainer.set_at).as_str() {
        "now" => "explainer just made".to_owned(),
        old => format!("explainer {old} old"),
    })
}

/// A few lines about `item`, for a footer or a card beside a list.
pub fn card(cx: &Context, item: &Item) -> Vec<Line<'static>> {
    item_card(cx, item, true)
}

/// A card whose selected row already identifies its ask.
pub fn card_in_context(cx: &Context, item: &Item) -> Vec<Line<'static>> {
    item_card(cx, item, false)
}

fn item_card(cx: &Context, item: &Item, show_tag: bool) -> Vec<Line<'static>> {
    let model = cx.model;
    let ask = model.ask_of(item);
    let ask_line = || {
        let title = ask
            .and_then(|a| model.ask(a))
            .map(|a| a.ask.title.clone())
            .unwrap_or_default();
        let label = if show_tag {
            format!("{} {title}", tag(ask))
        } else {
            title
        };
        Line::from(Span::styled(label, DIM))
    };
    match item {
        Item::Ask(id) => {
            let Some(a) = model.ask(*id) else {
                return Vec::new();
            };
            let mut lines = vec![Line::from(Span::styled(a.ask.title.clone(), BOLD))];
            let questions = a.open_questions.len();
            let mut about = Vec::new();
            if show_tag {
                about.push(id.to_string());
            }
            if let Source::Kitchen(kitchen) = &a.ask.source {
                about.push(format!("from {kitchen}"));
            }
            if let Some(explainer) = explainer_age(cx, *id) {
                about.push(format!("{explainer}: e open, E refresh"));
            }
            if !about.is_empty() {
                lines.push(Line::from(Span::styled(about.join(" · "), DIM)));
            }
            if questions > 0 {
                lines.push(Line::from(Span::styled("Waiting on you: a to answer", YOU)));
            }
            lines
        }
        Item::Question(id) => {
            let Some(q) = model.question(*id) else {
                return Vec::new();
            };
            let options: Vec<_> = q
                .options
                .iter()
                .enumerate()
                .map(|(n, c)| {
                    let mark = if n + 1 == q.recommend {
                        " (recommended)"
                    } else {
                        ""
                    };
                    format!("{} {}{mark}", n + 1, c.label)
                })
                .collect();
            let mut lines = vec![
                Line::from(Span::styled(first_line(&q.text).to_owned(), BOLD)),
                Line::from(Span::styled(options.join(" · "), YOU)),
                ask_line(),
            ];
            if q.text.trim() != first_line(&q.text) {
                lines.insert(
                    1,
                    Line::from(Span::styled("More to it: o reads it all", DIM)),
                );
            }
            lines
        }
        Item::Ticket(id) => {
            let Some(t) = model.ticket(id) else {
                return Vec::new();
            };
            vec![
                Line::from(vec![
                    Span::styled(format!("{} ", t.cook), BOLD),
                    Span::raw(first_line(&t.text).to_owned()),
                ]),
                Line::from(Span::styled(
                    format!("{} · {}", crate::state::short(&t.id), t.status),
                    DIM,
                )),
                ask_line(),
            ]
        }
        _ => {
            let owed = model.owed.iter().find(|o| o.item == *item);
            let text = owed
                .map(|o| owed_text(model, o, cx.now))
                .unwrap_or_default();
            vec![
                Line::from(Span::styled(text, SOUS)),
                Line::from(Span::styled("Waiting on the sous, not you", DIM)),
                ask_line(),
            ]
        }
    }
}

/// A question, its options and what became of it, as text.
pub fn question_text(q: &Question) -> String {
    let mut text = format!("{}\n", q.text);
    for (n, option) in q.options.iter().enumerate() {
        let recommended = if n + 1 == q.recommend {
            " (recommended)"
        } else {
            ""
        };
        text.push_str(&format!(
            "\n{}. {}{recommended}\n   {}",
            n + 1,
            option.label,
            option.reason
        ));
    }
    match (&q.state, &q.answer, &q.reason) {
        (QuestionState::Answered, Some(answer), _) => {
            let place = if answer.via == Via::Board {
                "on the board"
            } else {
                "in chat"
            };
            text.push_str(&format!("\n\nAnswered {place}: {}", answer.text));
        }
        (QuestionState::Withdrawn, _, reason) => {
            text.push_str("\n\nWithdrawn");
            if let Some(reason) = reason {
                text.push_str(&format!(": {reason}"));
            }
        }
        _ => {}
    }
    text
}

/// A ticket's state in a word or two and its colour, with how long it has been so.
pub fn ticket_state(model: &Model, ticket: &crate::state::Ticket, now: u64) -> Span<'static> {
    let (state, since, style) = match ticket.status.as_str() {
        "queued" => ("queued", None, DIM),
        "delivering" | "delivered" if model.blocked_on(&ticket.id).is_some() => {
            ("blocked", None, SOUS)
        }
        "delivering" | "delivered" => ("working", ticket.started_at, WORKING),
        outcome => (outcome, ticket.finished_at, outcome_style(outcome)),
    };
    let text = since.map_or_else(
        || state.to_owned(),
        |at| format!("{state} {}", age(now, at)),
    );
    Span::styled(text, style)
}

/// An item's ID and short title together, as chat and the board name it: `Q6 Which layout to
/// keep?`, `A3 Fix the login bug`, `3f2a1b9c eng · Check the fix`.
pub fn label(model: &Model, item: &Item) -> String {
    match item {
        Item::Ask(id) => match model.ask(*id) {
            Some(a) => format!("{id} {}", first_line(&a.ask.title)),
            None => id.to_string(),
        },
        Item::Question(id) => match model.question(*id) {
            Some(q) => format!("{id} {}", first_line(&q.text)),
            None => id.to_string(),
        },
        Item::Ticket(id) => match model.ticket(id) {
            Some(t) => format!(
                "{} {} · {}",
                crate::state::short(id),
                t.cook,
                first_line(&t.text)
            ),
            None => crate::state::short(id).to_owned(),
        },
        _ => String::new(),
    }
}
