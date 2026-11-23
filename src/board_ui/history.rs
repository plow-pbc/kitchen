//! An ask's history: what was said and decided on it, oldest first, with each ticket as one line
//! that carries its current state instead of a line per queued, started, finished and reported
//! event. Every entry wraps in full; the header stays put above it.

use super::{
    Context,
    digest::wrap,
    model::{EntryRow, Item, Model, age, first_line},
    widgets::{self, BOLD, DIM, SELECTED, SOUS, YOU},
};
use crate::board::{AskId, AskState, Author, Event, QuestionState, Source};
use ratatui::{
    Frame,
    layout::Rect,
    style::Style,
    text::{Line, Span},
    widgets::Paragraph,
};
use unicode_width::UnicodeWidthStr;

/// The ticket an event is about, when it is one of a ticket's lifecycle events.
fn lifecycle_ticket(event: &Event) -> Option<&str> {
    match event {
        Event::TicketQueued { ticket, .. }
        | Event::TicketStarted { ticket, .. }
        | Event::TicketFinished { ticket, .. }
        | Event::ReportArrived { ticket, .. } => Some(ticket),
        _ => None,
    }
}

/// The rows of `ask`'s history, oldest first: its entries, with each ticket's lifecycle events
/// folded into one ticket row where its latest one happened.
pub fn rows(model: &Model, ask: AskId) -> Vec<Item> {
    let entries: Vec<_> = model.thread(ask).collect();
    let mut rows = Vec::new();
    for (n, (index, row)) in entries.iter().enumerate() {
        let Some(ticket) = lifecycle_ticket(&row.entry.event) else {
            rows.push(Item::Entry(*index));
            continue;
        };
        // A head-chef message's own ticket is the message's row.
        if model.ticket(ticket).is_some_and(|t| t.head_chef) {
            continue;
        }
        let later = entries[n + 1..]
            .iter()
            .any(|(_, r)| lifecycle_ticket(&r.entry.event) == Some(ticket));
        if !later {
            rows.push(Item::Ticket(ticket.to_owned()));
        }
    }
    rows
}

/// The header: what this screen is, the ask's state, and how to read it.
fn header(cx: &Context, ask: AskId, width: usize) -> Vec<Line<'static>> {
    let Some(a) = cx.model.ask(ask) else {
        return vec![Line::from(Span::styled(format!("{ask} · history"), BOLD))];
    };
    let mut lines: Vec<_> = wrap(&format!("{ask} · {} · history", a.ask.title), width, 0, 2)
        .into_iter()
        .enumerate()
        .map(|(n, l)| {
            let pad = if n == 0 { "" } else { "  " };
            Line::from(Span::styled(format!("{pad}{l}"), BOLD))
        })
        .collect();
    let mut about = vec![
        match a.ask.state {
            AskState::Open => "open",
            AskState::Done => "done",
            AskState::Dropped => "dropped",
        }
        .to_owned(),
    ];
    if let Source::Kitchen(kitchen) = &a.ask.source {
        about.push(format!("from {kitchen}"));
    }
    about.extend(widgets::explainer_age(cx, ask));
    for l in wrap(&about.join(" · "), width, 0, 2) {
        lines.push(Line::from(Span::styled(l, DIM)));
    }
    lines.push(Line::default());
    lines
}

/// One row's text and style, without its age column, and for a ticket the state that ends its
/// one-row line.
fn row_text(cx: &Context, item: &Item) -> (String, Style, Option<Span<'static>>) {
    let model = cx.model;
    match item {
        Item::Ticket(id) => match model.ticket(id) {
            Some(t) => {
                let state = widgets::ticket_state(model, t, cx.now);
                let text = format!(
                    "{} {} {}",
                    crate::state::short(id),
                    t.cook,
                    first_line(&t.text)
                );
                let tail = Span::styled(format!(" — {}", state.content), state.style);
                (text, Style::new(), Some(tail))
            }
            None => (format!("ticket {}", crate::state::short(id)), DIM, None),
        },
        Item::Entry(index) => match model.entries.get(*index) {
            Some(row) => {
                let (text, style) = entry(model, row);
                (text, style, None)
            }
            None => (String::new(), DIM, None),
        },
        _ => (String::new(), DIM, None),
    }
}

fn entry(model: &Model, row: &EntryRow) -> (String, Style) {
    let delivery = |text: String| match row.delivery {
        Some(d) => format!("{text} ({})", widgets::delivery(d).content),
        None => text,
    };
    match &row.entry.event {
        Event::Message {
            from: Author::HeadChef,
            text,
            ..
        } => (delivery(format!("You: {}", text.trim())), BOLD),
        Event::Message {
            from: Author::Sous,
            text,
            ..
        } => (format!("Sous: {}", text.trim()), SOUS),
        Event::QuestionFiled { question } => match model.question(*question) {
            Some(q) => {
                let open = q.state == QuestionState::Open;
                let text = format!("{} asked: {}", q.id, q.text.trim());
                (text, if open { YOU } else { Style::new() })
            }
            None => (widgets::entry_text(model, row), DIM),
        },
        Event::QuestionAnswered { .. } => (delivery(widgets::entry_text(model, row)), YOU),
        _ => (widgets::entry_text(model, row), DIM),
    }
}

/// When a row happened: a ticket's latest lifecycle event, else its entry.
fn when(model: &Model, ask: AskId, item: &Item) -> Option<u64> {
    match item {
        Item::Entry(index) => model.entries.get(*index).map(|r| r.entry.at),
        Item::Ticket(id) => model
            .thread(ask)
            .filter(|(_, r)| lifecycle_ticket(&r.entry.event) == Some(id.as_str()))
            .map(|(_, r)| r.entry.at)
            .last(),
        _ => None,
    }
}

/// Draws `ask`'s history into `area`, row `selected` highlighted and kept in view.
pub fn draw(frame: &mut Frame, area: Rect, cx: &Context, ask: AskId, selected: Option<usize>) {
    let width = usize::from(area.width);
    let head = header(cx, ask, width);
    let head_height = u16::try_from(head.len())
        .unwrap_or(u16::MAX)
        .min(area.height);
    frame.render_widget(
        Paragraph::new(head),
        Rect {
            height: head_height,
            ..area
        },
    );
    let body = Rect {
        y: area.y + head_height,
        height: area.height - head_height,
        ..area
    };
    let mut lines = Vec::new();
    let mut chosen = (0, 0);
    let rows = rows(cx.model, ask);
    for (n, item) in rows.iter().enumerate() {
        let on = selected == Some(n);
        let at = when(cx.model, ask, item).map_or_else(String::new, |at| age(cx.now, at));
        let (text, style, tail) = row_text(cx, item);
        let start = lines.len();
        let mark = if on { "› " } else { "  " };
        let lead = Span::styled(format!("{mark}{at:>4} "), DIM);
        // A ticket is one row: its title cut to fit, its state always in view after it; the
        // whole text is a key away.
        if let Some(tail) = tail {
            let room = width.saturating_sub(7 + tail.content.width());
            let head = if room > 1 {
                widgets::truncate(&text, room)
            } else {
                String::new()
            };
            let line = Line::from(vec![lead, Span::styled(head, style), tail]);
            lines.push(if on { line.style(SELECTED) } else { line });
            if on {
                chosen = (start, lines.len());
            }
            continue;
        }
        // Each paragraph of the text wraps under the text, past the marker and age column.
        let mut first = true;
        for paragraph in text.split('\n') {
            for part in wrap(paragraph, width, 7, 7) {
                let lead = if first {
                    lead.clone()
                } else {
                    Span::raw(" ".repeat(7))
                };
                first = false;
                let line = Line::from(vec![lead, Span::styled(part, style)]);
                lines.push(if on { line.style(SELECTED) } else { line });
            }
        }
        if on {
            chosen = (start, lines.len());
        }
    }
    if rows.is_empty() {
        lines.push(Line::from(Span::styled("  nothing yet", DIM)));
    }
    let height = usize::from(body.height);
    let skip = chosen.0.min(chosen.1.saturating_sub(height));
    let lines: Vec<_> = lines.into_iter().skip(skip).take(height).collect();
    frame.render_widget(Paragraph::new(lines), body);
}
