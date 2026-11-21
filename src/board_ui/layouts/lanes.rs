//! The lanes show whose move comes next. The ranked ask tree gives the same work a home.
//! Each view keeps its own selection by item ID while the shell owns all drill-downs.

use crate::{
    board::AskState,
    board_ui::{
        Action, Context, Layout,
        digest::owed_text,
        model::{Item, age, first_line},
        widgets::{self, BOLD, Cursor, DIM, DONE, SOUS, WORKING, YOU, ask_tag},
    },
    state::Ticket,
};
use ratatui::{
    Frame,
    crossterm::event::{KeyCode, KeyEvent},
    layout::{Constraint, Layout as Split, Rect},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph, Wrap},
};

const WIDE: u16 = 100;
const DONE_SHOWN: usize = 5;

pub fn new() -> Box<dyn Layout> {
    Box::new(Lanes::default())
}

#[derive(Default)]
struct Lanes {
    lanes: Cursor,
    tree: Cursor,
    tree_focused: bool,
}

enum Row {
    Heading(&'static str),
    Empty,
    Item(Item, usize),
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
        ("Sous", owed),
        ("Cooks", cooks),
        ("Done", done),
    ] {
        rows.push(Row::Heading(heading));
        if items.is_empty() {
            rows.push(Row::Empty);
        }
        rows.extend(items.into_iter().map(|item| Row::Item(item, 0)));
    }
    rows
}

fn tree_rows(cx: &Context) -> Vec<Row> {
    let mut rows = vec![Row::Heading("Asks by priority")];
    for ask in cx.model.shown_asks() {
        rows.push(Row::Item(Item::Ask(ask.ask.id), ask.depth));
        rows.extend(
            ask.open_questions
                .iter()
                .map(|id| Row::Item(Item::Question(*id), ask.depth + 1)),
        );
        rows.extend(
            ask.tickets
                .iter()
                .map(|id| Row::Item(Item::Ticket(id.clone()), ask.depth + 1)),
        );
    }
    if rows.len() == 1 {
        rows.push(Row::Empty);
    }
    rows
}

fn items(rows: &[Row]) -> Vec<Item> {
    rows.iter()
        .filter_map(|row| match row {
            Row::Item(item, _) => Some(item.clone()),
            _ => None,
        })
        .collect()
}

fn ticket_state(ticket: &Ticket, now: u64) -> Span<'static> {
    let (state, since, style) = match ticket.status.as_str() {
        "queued" => ("queued", None, DIM),
        "delivering" | "delivered" => ("working", ticket.started_at, WORKING),
        outcome => (outcome, ticket.finished_at, DONE),
    };
    let text = since.map_or_else(
        || state.to_owned(),
        |at| format!("{state} {}", age(now, at)),
    );
    Span::styled(text, style)
}

fn item_line(
    cx: &Context,
    item: &Item,
    depth: usize,
    selected: bool,
    width: usize,
) -> Line<'static> {
    let m = cx.model;
    let (text, status) = match item {
        Item::Ask(id) => {
            let Some(ask) = m.ask(*id) else {
                return Line::default();
            };
            let state = if ask.waiting {
                Some(Span::styled("needs you", YOU))
            } else if ask.owed {
                Some(Span::styled("needs sous", SOUS))
            } else if ask.ask.state == AskState::Done {
                Some(Span::styled("done", DONE))
            } else {
                None
            };
            (
                Span::styled(first_line(&ask.ask.title).to_owned(), BOLD),
                state,
            )
        }
        Item::Question(id) => {
            let text = m.question(*id).map_or("", |q| first_line(&q.text));
            (Span::styled(text.to_owned(), YOU), None)
        }
        Item::Ticket(id) => {
            let Some(ticket) = m.ticket(id) else {
                return Line::default();
            };
            let text = format!("{} · {}", ticket.cook, first_line(&ticket.text));
            (Span::raw(text), Some(ticket_state(ticket, cx.now)))
        }
        _ => {
            let text = m
                .owed
                .iter()
                .find(|o| o.item == *item)
                .map(|o| owed_text(m, o, cx.now))
                .unwrap_or_default();
            (Span::styled(text, SOUS), None)
        }
    };
    // Deep trees still leave room for the ask ID and a readable summary.
    let indent = Span::raw("  ".repeat(depth.min(width / 12)));
    let tag = Span::styled(format!("{} ", ask_tag(m.ask_of(item))), DIM);
    widgets::row(selected, vec![indent, tag, text], status, width)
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
            Row::Item(item, depth) => {
                let active = selected == Some(item);
                if active {
                    keep = lines.len();
                }
                lines.push(item_line(cx, item, *depth, active, usize::from(area.width)));
            }
        }
    }
    widgets::scrolled(frame, area, lines, keep);
}

impl Layout for Lanes {
    fn draw(&mut self, frame: &mut Frame, area: Rect, cx: &Context) {
        let [body, footer] =
            Split::vertical([Constraint::Fill(1), Constraint::Length(5)]).areas(area);
        let lanes = lane_rows(cx);
        let tree = tree_rows(cx);
        let (active, cursor) = if self.tree_focused {
            (&tree, &mut self.tree)
        } else {
            (&lanes, &mut self.lanes)
        };
        let item = cursor.selected(&items(active));
        if body.width >= WIDE {
            let [left, right] = Split::horizontal([Constraint::Fill(5), Constraint::Fill(3)])
                .spacing(3)
                .areas(body);
            let (lane_item, tree_item) = if self.tree_focused {
                (None, item.as_ref())
            } else {
                (item.as_ref(), None)
            };
            draw_rows(frame, left, cx, &lanes, lane_item);
            draw_rows(frame, right, cx, &tree, tree_item);
        } else {
            draw_rows(frame, body, cx, active, item.as_ref());
        }

        if let Some(item) = item {
            let card = match &item {
                Item::Ask(id) => cx.model.ask(*id).map_or_else(Vec::new, |ask| {
                    vec![Line::raw(format!("{id} {}", ask.ask.title))]
                }),
                _ => widgets::card(cx, &item),
            };
            frame.render_widget(
                Paragraph::new(card)
                    .block(Block::default().borders(Borders::TOP).border_style(DIM))
                    .wrap(Wrap { trim: true }),
                footer,
            );
        }
    }

    fn key(&mut self, key: KeyEvent, cx: &Context) -> Option<Action> {
        if key.code == KeyCode::Tab {
            self.tree_focused = !self.tree_focused;
            return None;
        }
        let (rows, cursor) = if self.tree_focused {
            (tree_rows(cx), &mut self.tree)
        } else {
            (lane_rows(cx), &mut self.lanes)
        };
        let items = items(&rows);
        let item = cursor.selected(&items);
        let ask = item.as_ref().and_then(|item| cx.model.ask_of(item));
        match key.code {
            KeyCode::Down | KeyCode::Char('j') => cursor.step(&items, 1),
            KeyCode::Up | KeyCode::Char('k') => cursor.step(&items, -1),
            KeyCode::Char('g') => cursor.select(&items, 0),
            KeyCode::Char('G') => cursor.select(&items, items.len().saturating_sub(1)),
            KeyCode::Enter => return Some(ask.map_or(Action::OpenText(item?), Action::OpenThread)),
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
            KeyCode::Char('J') => return Some(Action::Jump(item?)),
            KeyCode::Char('e') => return Some(Action::OpenExplainer(ask?)),
            KeyCode::Char('E') => return Some(Action::RefreshExplainer(ask?)),
            _ => {}
        }
        None
    }

    fn hint(&self) -> &'static str {
        if self.tree_focused {
            "Tab lanes · ↑↓ ↵ open · a answer · m msg"
        } else {
            "Tab asks · ↑↓ ↵ open · a answer · m msg"
        }
    }
}
