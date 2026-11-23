//! The lanes show whose move comes next: questions for you, what the sous owes, the cooks'
//! work and what finished. On a wide screen everything about the selected row sits beside them;
//! on a narrow one a short card sits below and Enter drills down. The ranked ask tree is the
//! Tree layout's.

use crate::board_ui::{
    Action, Context, Layout, Selected, detail,
    digest::owed_text,
    model::{Item, first_line},
    widgets::{self, BOLD, Cursor, DIM, SOUS, YOU, ask_tag},
};
use ratatui::{
    Frame,
    buffer::Buffer,
    crossterm::event::{KeyCode, KeyEvent},
    layout::{Constraint, Layout as Split, Rect},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph, Widget, Wrap},
};

const WIDE: u16 = 100;
const DONE_SHOWN: usize = 5;

pub fn new() -> Box<dyn Layout> {
    Box::new(Lanes::default())
}

#[derive(Default)]
struct Lanes {
    lanes: Cursor,
    /// The item the detail pane showed last frame, and how far it is scrolled.
    shown: Option<Item>,
    scroll: usize,
    /// The last frame had room for the detail pane.
    wide: bool,
}

enum Row {
    Heading(&'static str),
    Empty,
    Item(Item),
}

fn lane_rows(cx: &Context) -> Vec<Row> {
    let m = cx.model;
    let questions: Vec<_> = m.waiting.iter().copied().map(Item::Question).collect();
    let owed = m.owed.iter().map(|o| o.item.clone()).collect();
    let cooks = m
        .working
        .iter()
        .chain(&m.queued)
        .cloned()
        .map(Item::Ticket)
        .collect();
    let done = m
        .done
        .iter()
        .take(DONE_SHOWN)
        .cloned()
        .map(Item::Ticket)
        .collect();
    let mut rows = Vec::new();
    for (heading, items) in [
        ("You", questions),
        ("Sous owes", owed),
        ("Cooks", cooks),
        ("Done", done),
    ] {
        rows.push(Row::Heading(heading));
        if items.is_empty() {
            rows.push(Row::Empty);
        }
        rows.extend(items.into_iter().map(Row::Item));
    }
    rows
}

fn items(rows: &[Row]) -> Vec<Item> {
    rows.iter()
        .filter_map(|row| match row {
            Row::Item(item) => Some(item.clone()),
            _ => None,
        })
        .collect()
}

fn item_line(cx: &Context, item: &Item, selected: bool, width: usize) -> Line<'static> {
    let m = cx.model;
    // The row's own ID, after its ask's, so a chat reference finds it.
    let id;
    let (text, status) = match item {
        Item::Question(q) => {
            id = Some(q.to_string());
            let text = m.question(*q).map_or("", |q| first_line(&q.text));
            (Span::styled(text.to_owned(), YOU), None)
        }
        Item::Ticket(t) => {
            let Some(ticket) = m.ticket(t) else {
                return Line::default();
            };
            id = Some(crate::state::short(t).to_owned());
            let text = format!("{} · {}", ticket.cook, first_line(&ticket.text));
            (
                Span::raw(text),
                Some(widgets::ticket_state(m, ticket, cx.now)),
            )
        }
        _ => {
            id = m.owed_id(item);
            let text = m
                .owed
                .iter()
                .find(|o| o.item == *item)
                .map(|o| owed_text(m, o, cx.now))
                .unwrap_or_default();
            (Span::styled(text, SOUS), None)
        }
    };
    let mut left = vec![Span::styled(format!("{} ", ask_tag(m.ask_of(item))), DIM)];
    left.extend(id.map(|id| Span::styled(format!("{id} "), DIM)));
    left.push(text);
    widgets::row(selected, left, status, width)
}

fn draw_rows(frame: &mut Frame, area: Rect, cx: &Context, rows: &[Row], selected: Option<&Item>) {
    let mut lines = Vec::new();
    let mut keep = 0;
    for row in rows {
        match row {
            Row::Heading(title) => {
                if !lines.is_empty() {
                    lines.push(Line::default());
                }
                lines.push(Line::styled(*title, BOLD));
            }
            Row::Empty => lines.push(Line::styled("  —", DIM)),
            Row::Item(item) => {
                let active = selected == Some(item);
                if active {
                    keep = lines.len();
                }
                lines.push(item_line(cx, item, active, usize::from(area.width)));
            }
        }
    }
    widgets::scrolled(frame, area, lines, keep);
}

fn draw_card(frame: &mut Frame, area: Rect, cx: &Context, item: &Item) {
    let border = Block::default().borders(Borders::TOP).border_style(DIM);
    let mut content = border.inner(area);
    frame.render_widget(border, area);
    if content.height == 0 || content.width < 2 {
        return;
    }

    // Reserve a column for the overflow marker without clipping a wide glyph.
    content.width -= 1;
    let paragraph = Paragraph::new(widgets::card_in_context(cx, item)).wrap(Wrap { trim: true });
    let probe_area = Rect::new(0, 0, content.width, 1);
    let mut probe = Buffer::empty(probe_area);
    Widget::render(
        paragraph.clone().scroll((content.height, 0)),
        probe_area,
        &mut probe,
    );
    frame.render_widget(paragraph, content);
    if probe.content.iter().any(|cell| cell.symbol() != " ") {
        frame
            .buffer_mut()
            .set_string(content.right(), content.bottom() - 1, "…", DIM);
    }
}

/// Draws `item`'s whole detail into `area` from line `scroll`, keeping the last line in view,
/// and returns the scroll it drew at.
fn draw_detail(frame: &mut Frame, area: Rect, cx: &Context, item: &Item, scroll: usize) -> usize {
    let border = Block::default().borders(Borders::LEFT).border_style(DIM);
    let content = border.inner(area);
    frame.render_widget(border, area);
    let content = Rect {
        x: content.x + 1,
        width: content.width.saturating_sub(1),
        ..content
    };
    let lines = detail::lines(cx, item, usize::from(content.width));
    let height = usize::from(content.height);
    let scroll = scroll.min(lines.len().saturating_sub(height));
    let more = lines.len() > scroll + height;
    let shown: Vec<_> = lines.into_iter().skip(scroll).take(height).collect();
    frame.render_widget(Paragraph::new(shown), content);
    if more && content.width > 0 && content.height > 0 {
        frame
            .buffer_mut()
            .set_string(content.right() - 1, content.bottom() - 1, "↓", DIM);
    }
    scroll
}

impl Layout for Lanes {
    fn draw(&mut self, frame: &mut Frame, area: Rect, cx: &Context) {
        let rows = lane_rows(cx);
        let items = items(&rows);
        self.lanes.follow(&items, cx.model);
        let item = self.lanes.selected(&items);
        if item != self.shown {
            self.scroll = 0;
        }
        self.shown = item.clone();
        self.wide = area.width >= WIDE;
        if self.wide {
            let [left, right] = Split::horizontal([Constraint::Fill(1), Constraint::Fill(1)])
                .spacing(1)
                .areas(area);
            draw_rows(frame, left, cx, &rows, item.as_ref());
            if let Some(item) = &item {
                self.scroll = draw_detail(frame, right, cx, item, self.scroll);
            }
            return;
        }
        self.shown = None;
        let [body, footer] = Split::vertical([
            Constraint::Fill(1),
            Constraint::Length(5.min(area.height / 3)),
        ])
        .areas(area);
        draw_rows(frame, body, cx, &rows, item.as_ref());
        if let Some(item) = item {
            draw_card(frame, footer, cx, &item);
        }
    }

    fn key(&mut self, key: KeyEvent, cx: &Context) -> Option<Action> {
        let items = items(&lane_rows(cx));
        self.lanes.follow(&items, cx.model);
        let cursor = &mut self.lanes;
        let item = cursor.selected(&items);
        let ask = item.as_ref().and_then(|item| cx.model.ask_of(item));
        match key.code {
            KeyCode::Down | KeyCode::Char('j') => cursor.step(&items, 1),
            KeyCode::Up | KeyCode::Char('k') => cursor.step(&items, -1),
            KeyCode::Char('g') => cursor.select(&items, 0),
            KeyCode::Char('G') => cursor.select(&items, items.len().saturating_sub(1)),
            KeyCode::Char('J') | KeyCode::PageDown | KeyCode::Char(' ') => self.scroll += 3,
            KeyCode::Char('K') | KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(3),
            KeyCode::Enter => {
                return match (ask, item?) {
                    (_, Item::Question(id)) => Some(Action::Answer(id)),
                    (Some(ask), _) => Some(Action::OpenThread(ask)),
                    (None, item) => Some(Action::OpenText(item)),
                };
            }
            KeyCode::Char('o') => return Some(Action::OpenText(item?)),
            KeyCode::Char('a') => {
                return match item? {
                    Item::Question(id) => Some(Action::Answer(id)),
                    _ => cx
                        .model
                        .open_questions(ask?)
                        .next()
                        .map(|q| Action::Answer(q.id)),
                };
            }
            KeyCode::Char('m') => {
                return Some(Action::Compose {
                    ask: ask?,
                    text: String::new(),
                });
            }
            KeyCode::Char('c') => return Some(Action::Jump(item?)),
            KeyCode::Char('s') => return Some(Action::JumpToSous(ask)),
            KeyCode::Char('e') => return Some(Action::OpenExplainer(ask?)),
            KeyCode::Char('E') => return Some(Action::RefreshExplainer(ask?)),
            _ => {}
        }
        None
    }

    fn hint(&self) -> &'static str {
        if self.shown.is_some() {
            "↵ open · J/K scroll detail · o read · a answer · m message"
        } else {
            "↵ open · o read · a answer · m message"
        }
    }

    fn detail(&self) -> Option<Item> {
        self.shown.clone()
    }

    fn select(&mut self, item: &Item, cx: &Context) -> Selected {
        let items = items(&lane_rows(cx));
        let Some(index) = items.iter().position(|i| i == item) else {
            return Selected::No;
        };
        self.lanes.select(&items, index);
        if self.wide {
            Selected::WithDetail
        } else {
            Selected::Row
        }
    }
}
