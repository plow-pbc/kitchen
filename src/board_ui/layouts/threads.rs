//! Threads groups conversations by who owes the next move. It keeps only navigation state;
//! delivery, answers, and full-text views belong to the shared board shell.

use crate::{
    board::{AskId, AskState, Event, QuestionId},
    board_ui::{
        Action, Context, Item, Layout, Model, Selected,
        digest::owed_text,
        model::{AskRow, OwedKind, age, first_line},
        widgets::{self, BOLD, Cursor, DIM, DONE, SOUS, WORKING, YOU, ask_tag},
    },
};
use ratatui::{
    Frame,
    crossterm::event::{KeyCode, KeyEvent},
    layout::{Constraint, Layout as Split, Rect},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
};

use std::collections::HashSet;

const WIDE: u16 = 96;
const DONE_SHOWN: usize = 5;

pub fn new() -> Box<dyn Layout> {
    Box::new(Threads::default())
}

#[derive(Default)]
struct Threads {
    channels: Cursor,
    conversation: Cursor,
    ask: Option<AskId>,
    focused: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Turn {
    You,
    Sous,
    Quiet,
}

impl Turn {
    fn of(model: &Model, row: &AskRow) -> Self {
        if row.waiting {
            Self::You
        } else if row.owed || model.owed.iter().any(|o| o.ask == Some(row.ask.id)) {
            Self::Sous
        } else {
            Self::Quiet
        }
    }

    fn heading(self) -> Span<'static> {
        match self {
            Self::You => Span::styled("Waiting on you", YOU),
            Self::Sous => Span::styled("Owed by the sous", SOUS),
            Self::Quiet => Span::styled("Quiet", BOLD),
        }
    }
}

fn work(model: &Model) -> impl Iterator<Item = Item> {
    model
        .working
        .iter()
        .chain(&model.queued)
        .chain(model.done.iter().take(DONE_SHOWN))
        .cloned()
        .map(Item::Ticket)
}

fn channels(model: &Model) -> Vec<Item> {
    let mut asks: Vec<_> = model.shown_asks().collect();
    asks.sort_by_key(|row| Turn::of(model, row));
    asks.into_iter()
        .map(|row| Item::Ask(row.ask.id))
        .chain(
            model
                .owed
                .iter()
                .filter(|o| o.ask.is_none())
                .map(|o| o.item.clone()),
        )
        .chain(work(model).filter(|item| model.ask_of(item).is_none()))
        .collect()
}

/// What a conversation shows, oldest first, then its open questions, which sit pinned under
/// the timeline as answerable cards.
fn conversation(model: &Model, ask: AskId) -> Vec<Item> {
    let recorded_work: HashSet<_> = model
        .thread(ask)
        .filter_map(|(_, row)| match &row.entry.event {
            Event::TicketQueued { ticket, .. }
            | Event::TicketStarted { ticket, .. }
            | Event::TicketFinished { ticket, .. } => Some(ticket.as_str()),
            _ => None,
        })
        .collect();
    let open = |question: &QuestionId| {
        model
            .ask(ask)
            .is_some_and(|a| a.open_questions.contains(question))
    };
    model
        .owed
        .iter()
        .filter(|o| o.ask == Some(ask) && !matches!(o.item, Item::Entry(_)))
        .map(|o| o.item.clone())
        // A relink can leave a ticket's earlier events in another thread.
        .chain(work(model).filter(|item| {
            matches!(item, Item::Ticket(id) if !recorded_work.contains(id.as_str()))
                && model.ask_of(item) == Some(ask)
        }))
        // An open question shows as its card instead.
        .chain(
            model
                .thread(ask)
                .filter_map(|(index, row)| match &row.entry.event {
                    Event::QuestionFiled { question } if open(question) => None,
                    _ => Some(Item::Entry(index)),
                }),
        )
        .chain(model.open_questions(ask).map(|q| Item::Question(q.id)))
        .collect()
}

fn work_line(cx: &Context, item: &Item, selected: bool, width: usize) -> Line<'static> {
    let model = cx.model;
    let mut left = Vec::new();
    if model.ask_of(item).is_none() {
        left.push(Span::styled(format!("{} ", ask_tag(None)), DIM));
    }
    if let Item::Ticket(id) = item
        && let Some(ticket) = model.ticket(id)
    {
        let state = match ticket.status.as_str() {
            "queued" => Span::styled("queued", DIM),
            "delivered" | "delivering" if model.blocked_on(id).is_some() => {
                Span::styled("blocked", SOUS)
            }
            "delivered" | "delivering" => Span::styled("working", WORKING),
            outcome => {
                let elapsed = ticket
                    .finished_at
                    .map_or_else(String::new, |t| format!(" {}", age(cx.now, t)));
                Span::styled(
                    format!("{outcome}{elapsed}"),
                    widgets::outcome_style(outcome),
                )
            }
        };
        left.push(Span::styled(format!("{} ", crate::state::short(id)), DIM));
        let text = format!("{} · {}", ticket.cook, first_line(&ticket.text));
        left.push(Span::raw(text));
        return widgets::row(selected, left, Some(state), width);
    }
    let text = model
        .owed
        .iter()
        .find(|o| o.item == *item)
        .map_or_else(String::new, |o| owed_text(model, o, cx.now));
    if let Some(id) = model.owed_id(item) {
        left.push(Span::styled(format!("{id} "), DIM));
    }
    left.push(Span::styled(text, SOUS));
    widgets::row(selected, left, None, width)
}

fn draw_channels(
    frame: &mut Frame,
    area: Rect,
    cx: &Context,
    items: &[Item],
    selected: Option<usize>,
) {
    let mut lines = Vec::new();
    let mut group = None;
    let mut keep = 0;
    let mut unlinked = false;
    for (index, item) in items.iter().enumerate() {
        let on = selected == Some(index);
        let width = usize::from(area.width);
        let line = if let Item::Ask(id) = item {
            let Some(row) = cx.model.ask(*id) else {
                continue;
            };
            let turn = Turn::of(cx.model, row);
            if group != Some(turn) {
                if !lines.is_empty() {
                    lines.push(Line::default());
                }
                lines.push(Line::from(turn.heading()));
                group = Some(turn);
            }
            let title = format!("[{id}] {}", first_line(&row.ask.title));
            let state = (row.ask.state == AskState::Done).then(|| Span::styled("done", DONE));
            widgets::row(on, vec![Span::raw(title)], state, width)
        } else {
            if !unlinked {
                if !lines.is_empty() {
                    lines.push(Line::default());
                }
                lines.push(Line::styled("Unlinked work", BOLD));
                unlinked = true;
            }
            work_line(cx, item, on, width)
        };
        if on {
            keep = lines.len();
        }
        lines.push(line);
    }
    if items.is_empty() {
        lines.push(Line::styled("No asks yet", DIM));
    }
    widgets::scrolled(frame, area, lines, keep);
}

fn thread_lines(cx: &Context, item: &Item, selected: bool, width: usize) -> Vec<Line<'static>> {
    let model = cx.model;
    match item {
        Item::Entry(index) => {
            let row = &model.entries[*index];
            let when = age(cx.now, row.entry.at);
            let reply_owed = model
                .owed
                .iter()
                .any(|o| o.item == *item && o.kind == OwedKind::Unanswered);
            let status = if reply_owed {
                Some(Span::styled("reply owed", SOUS))
            } else {
                row.delivery.map(widgets::delivery)
            };
            vec![widgets::row(
                selected,
                vec![
                    Span::styled(format!("{when:>3}  "), DIM),
                    Span::raw(widgets::entry_text(model, row)),
                ],
                status,
                width,
            )]
        }
        Item::Question(id) => {
            let Some(q) = model.question(*id) else {
                return Vec::new();
            };
            let options = q
                .options
                .iter()
                .enumerate()
                .map(|(index, option)| {
                    let recommended = if index + 1 == q.recommend {
                        " (recommended)"
                    } else {
                        ""
                    };
                    format!("{}{recommended}", first_line(&option.label))
                })
                .collect::<Vec<_>>()
                .join(" / ");
            vec![
                widgets::row(
                    selected,
                    vec![Span::styled(format!("{id} · Decision"), YOU)],
                    selected.then(|| Span::raw("Enter answer")),
                    width,
                ),
                Line::raw(format!(
                    "    {}",
                    widgets::truncate(first_line(&q.text), width.saturating_sub(4))
                )),
                Line::styled(
                    format!(
                        "    {}",
                        widgets::truncate(&options, width.saturating_sub(4))
                    ),
                    DIM,
                ),
            ]
        }
        _ => vec![work_line(cx, item, selected, width)],
    }
}

fn draw_conversation(
    frame: &mut Frame,
    area: Rect,
    cx: &Context,
    ask: AskId,
    items: &[Item],
    selected: Option<usize>,
    focused: bool,
) {
    let Some(row) = cx.model.ask(ask) else { return };
    let page = row.ask.explainer.as_ref();
    let [title, explainer, timeline, compose] = Split::vertical([
        Constraint::Length(1),
        Constraint::Length(if page.is_some() { 2 } else { 1 }),
        Constraint::Fill(1),
        Constraint::Length(2),
    ])
    .areas(area);
    let width = usize::from(area.width);
    frame.render_widget(
        Line::styled(widgets::truncate(first_line(&row.ask.title), width), BOLD),
        title,
    );
    if let Some(page) = page {
        let label = "Explainer · ";
        let age = format!(" · {}", age(cx.now, page.set_at));
        let link_width = width.saturating_sub(label.chars().count() + age.chars().count());
        frame.render_widget(
            Line::from(vec![
                Span::styled(label, BOLD),
                Span::raw(widgets::truncate(first_line(&page.link), link_width)),
                Span::styled(age, DIM),
            ]),
            explainer,
        );
    }
    let card_width = usize::from(timeline.width);
    let mut cards = Vec::new();
    let mut card_keep = 0;
    let mut lines = Vec::new();
    // Without a selected entry the timeline shows its newest.
    let mut keep = None;
    for (index, item) in items.iter().enumerate() {
        let on = selected == Some(index);
        if matches!(item, Item::Question(_)) {
            cards.extend(thread_lines(cx, item, on && focused, card_width));
            if on {
                card_keep = cards.len().saturating_sub(1);
            }
            continue;
        }
        lines.extend(thread_lines(cx, item, on && focused, card_width));
        if on {
            keep = Some(lines.len().saturating_sub(1));
        }
    }
    if lines.is_empty() && cards.is_empty() {
        lines.push(Line::styled("No messages or events yet", DIM));
    }
    // The open questions stay in view under the timeline, taking at most half its room.
    let card_rows = u16::try_from(cards.len())
        .unwrap_or(u16::MAX)
        .min(timeline.height / 2);
    let [timeline, pinned] =
        Split::vertical([Constraint::Fill(1), Constraint::Length(card_rows)]).areas(timeline);
    let keep = keep.unwrap_or(lines.len().saturating_sub(1));
    widgets::scrolled(frame, timeline, lines, keep);
    widgets::scrolled(frame, pinned, cards, card_keep);
    frame.render_widget(
        Paragraph::new(Line::styled("Message the sous…  (m)", DIM))
            .block(Block::new().borders(Borders::TOP).border_style(DIM)),
        compose,
    );
}

fn entry_point(items: &[Item]) -> usize {
    items
        .iter()
        .position(|item| matches!(item, Item::Question(_)))
        .unwrap_or_else(|| items.len().saturating_sub(1))
}

impl Threads {
    fn select_ask(&mut self, model: &Model, ask: Option<AskId>) -> Vec<Item> {
        let items = ask.map_or_else(Vec::new, |id| conversation(model, id));
        if self.ask != ask {
            self.focused = false;
            self.ask = ask;
            self.conversation.select(&items, entry_point(&items));
        }
        items
    }
}

impl Layout for Threads {
    fn draw(&mut self, frame: &mut Frame, area: Rect, cx: &Context) {
        let wide = area.width >= WIDE;
        let channels = channels(cx.model);
        self.channels.follow(&channels, cx.model);
        let selected = self.channels.resolve(&channels);
        let ask = selected.and_then(|i| cx.model.ask_of(&channels[i]));
        let items = self.select_ask(cx.model, ask);
        let [left, right] = if wide {
            Split::horizontal([Constraint::Percentage(40), Constraint::Fill(1)])
                .spacing(2)
                .areas(area)
        } else {
            [area, area]
        };
        if wide || !self.focused {
            draw_channels(frame, left, cx, &channels, selected);
        }
        if (wide || self.focused)
            && let Some(ask) = ask
        {
            let selected = self.conversation.resolve(&items);
            draw_conversation(frame, right, cx, ask, &items, selected, self.focused);
        }
    }

    fn key(&mut self, key: KeyEvent, cx: &Context) -> Option<Action> {
        let channels = channels(cx.model);
        self.channels.follow(&channels, cx.model);
        let channel = self.channels.selected(&channels);
        let ask = channel.as_ref().and_then(|item| cx.model.ask_of(item));
        let was_focused = self.focused;
        let items = self.select_ask(cx.model, ask);
        if was_focused && !self.focused {
            return Some(Action::KeyHandled);
        }
        if !self.focused
            && ask.is_some()
            && matches!(key.code, KeyCode::Enter | KeyCode::Right | KeyCode::Tab)
        {
            self.conversation.select(&items, entry_point(&items));
            self.focused = true;
            return None;
        }
        let (cursor, rows) = if self.focused {
            (&mut self.conversation, &items)
        } else {
            (&mut self.channels, &channels)
        };
        match key.code {
            KeyCode::Down | KeyCode::Char('j') => cursor.step(rows, 1),
            KeyCode::Up | KeyCode::Char('k') => cursor.step(rows, -1),
            KeyCode::Char('g') => cursor.select(rows, 0),
            KeyCode::Char('G') => cursor.select(rows, rows.len().saturating_sub(1)),
            KeyCode::Left | KeyCode::Tab => self.focused = false,
            KeyCode::Esc | KeyCode::Char('q') if self.focused => {
                self.focused = false;
                return Some(Action::KeyHandled);
            }
            KeyCode::Enter => {
                return Some(match cursor.selected(rows)? {
                    Item::Question(q) => Action::Answer(q),
                    item => Action::OpenText(item),
                });
            }
            KeyCode::Char('a') => {
                if self.focused
                    && let Some(Item::Question(q)) = cursor.selected(rows)
                {
                    return Some(Action::Answer(q));
                }
                return cx
                    .model
                    .open_questions(ask?)
                    .next()
                    .map(|q| Action::Answer(q.id));
            }
            KeyCode::Char('m') => {
                return Some(Action::Compose {
                    ask: ask?,
                    text: String::new(),
                });
            }
            KeyCode::Char('c') => return cursor.selected(rows).map(Action::Jump),
            KeyCode::Char('s') => return Some(Action::JumpToSous(ask)),
            KeyCode::Char('e') => return Some(Action::OpenExplainer(ask?)),
            KeyCode::Char('E') => return Some(Action::RefreshExplainer(ask?)),
            _ => {}
        }
        None
    }

    fn select(&mut self, item: &Item, cx: &Context) -> Selected {
        let model = cx.model;
        let channels = channels(model);
        let ask = model
            .ask_of(item)
            .filter(|a| channels.contains(&Item::Ask(*a)));
        let channel = ask.map_or_else(|| item.clone(), Item::Ask);
        let Some(index) = channels.iter().position(|c| *c == channel) else {
            return Selected::No;
        };
        self.channels.select(&channels, index);
        let items = self.select_ask(model, ask);
        if matches!(item, Item::Ask(_)) || channel == *item {
            self.focused = false;
            return Selected::Row;
        }
        let Some(index) = items.iter().position(|i| i == item) else {
            return Selected::No;
        };
        self.conversation.select(&items, index);
        self.focused = true;
        Selected::Row
    }

    fn hint(&self) -> &'static str {
        "↑↓ · ↵ open · a answer · m message"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board_ui::model::tests::{model, state};
    use ratatui::{Terminal, backend::TestBackend, crossterm::event::KeyModifiers};

    fn press(layout: &mut Threads, cx: &Context, code: KeyCode) -> Option<Action> {
        layout.key(KeyEvent::new(code, KeyModifiers::NONE), cx)
    }

    fn screen(layout: &mut Threads, cx: &Context, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| layout.draw(frame, frame.area(), cx))
            .unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .chunks(usize::from(width))
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn narrow_thread_opens_and_answers_inline_then_returns_to_channels() {
        let model = model(&state());
        let cx = Context {
            model: &model,
            now: 0,
            fetched: &Default::default(),
            fetch_error: None,
        };
        let mut layout = Threads::default();
        let list = screen(&mut layout, &cx, 60, 28);
        assert!(list.find("Waiting on you").unwrap() < list.find("Owed by the sous").unwrap());
        assert!(!list.contains("Old idea"));
        assert!(!list.contains("Explainer"));

        assert_eq!(press(&mut layout, &cx, KeyCode::Enter), None);
        let thread = screen(&mut layout, &cx, 60, 28);
        assert!(!thread.contains("Explainer"));
        assert!(!thread.contains("[A1]"));
        assert!(thread.contains("Enter answer"));
        assert!(thread.contains("Ship today, or wait for review?"));
        assert!(thread.contains("Ship today (recommended)"));
        assert!(thread.contains("Message the sous"));
        assert_eq!(
            press(&mut layout, &cx, KeyCode::Enter),
            Some(Action::Answer(model.waiting[0]))
        );
        assert_eq!(
            press(&mut layout, &cx, KeyCode::Char('m')),
            Some(Action::Compose {
                ask: model.asks[0].ask.id,
                text: String::new()
            })
        );
        press(&mut layout, &cx, KeyCode::Left);
        assert!(!screen(&mut layout, &cx, 60, 28).contains("Message the sous"));
    }

    #[test]
    fn a_long_thread_shows_its_newest_entries_with_its_open_question_pinned_in_view() {
        let mut state = state();
        for n in 1..=40 {
            state
                .post(AskId(1), crate::board::Author::Sous, &format!("Update {n}"))
                .unwrap();
        }
        let model = model(&state);
        let cx = Context {
            model: &model,
            now: 0,
            fetched: &Default::default(),
            fetch_error: None,
        };
        let mut layout = Threads::default();
        let preview = screen(&mut layout, &cx, 120, 35);
        for want in [
            "Sous: Update 40",
            "Q1 · Decision",
            "Ship today, or wait for review?",
            "Ship today (recommended) / Wait",
            "Message the sous",
        ] {
            assert!(preview.contains(want), "missing {want:?} in\n{preview}");
        }
        assert!(!preview.contains("Sous: Update 1\n"), "{preview}");
        // Opened at 60 columns: the question is where the selection lands, still with the newest.
        assert_eq!(press(&mut layout, &cx, KeyCode::Enter), None);
        let thread = screen(&mut layout, &cx, 60, 28);
        assert!(thread.contains("Sous: Update 40"), "{thread}");
        assert!(thread.contains("Enter answer"), "{thread}");
        assert_eq!(
            press(&mut layout, &cx, KeyCode::Enter),
            Some(Action::Answer(model.waiting[0]))
        );
    }

    #[test]
    fn wide_thread_shows_the_selected_channel_alongside_its_work_and_messages() {
        let model = model(&state());
        let cx = Context {
            model: &model,
            now: 0,
            fetched: &Default::default(),
            fetch_error: None,
        };
        let mut layout = Threads::default();
        press(&mut layout, &cx, KeyCode::Down);
        let split = screen(&mut layout, &cx, 120, 33);
        assert!(split.contains("Waiting on you"));
        assert!(!split.contains("Explainer"));
        assert!(!split.contains("Enter answer"));
        assert!(!split.contains("eng · Write a failing test"));
        assert!(split.contains("eng finished"));
        assert!(split.contains("Sous: Yes"));
        assert!(split.contains("You: Then fix it"));
    }
}
