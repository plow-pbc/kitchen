//! The placeholder layout: the digest's sections as one selectable list, with a short card for
//! the selected row underneath. Plain on purpose; it shows what the shell gives every layout.

use crate::board_ui::{
    Action, Context, Layout,
    digest::owed_text,
    model::{Item, age, first_line},
    widgets::{self, BOLD, Cursor, DIM, DONE, SOUS, WORKING, YOU, ask_tag},
};
use ratatui::{
    Frame,
    crossterm::event::{KeyCode, KeyEvent},
    layout::{Constraint, Layout as Split, Rect},
    style::Style,
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph, Wrap},
};

/// How many finished tickets the list shows.
const DONE_SHOWN: usize = 5;

#[derive(Default)]
pub struct Basic {
    cursor: Cursor,
}

/// One line of the list: a section title, or an item.
enum Row {
    Title(&'static str, Style),
    Empty,
    Item(Item),
}

fn rows(cx: &Context) -> Vec<Row> {
    let model = cx.model;
    let mut rows = vec![Row::Title("Waiting on you", YOU)];
    rows.extend(model.waiting.iter().map(|q| Row::Item(Item::Question(*q))));
    if model.waiting.is_empty() {
        rows.push(Row::Empty);
    }
    rows.push(Row::Title("Owed by the sous", SOUS));
    rows.extend(model.owed.iter().map(|o| Row::Item(o.item.clone())));
    if model.owed.is_empty() {
        rows.push(Row::Empty);
    }
    let work: Vec<_> = model.working.iter().chain(&model.queued).collect();
    if !work.is_empty() {
        rows.push(Row::Title("Cooks", BOLD));
        rows.extend(work.into_iter().map(|t| Row::Item(Item::Ticket(t.clone()))));
    }
    if !model.done.is_empty() {
        rows.push(Row::Title("Done", BOLD));
        let done = model.done.iter().take(DONE_SHOWN);
        rows.extend(done.map(|t| Row::Item(Item::Ticket(t.clone()))));
    }
    rows.push(Row::Title("Asks", BOLD));
    rows.extend(model.shown_asks().map(|a| Row::Item(Item::Ask(a.ask.id))));
    rows
}

fn items(rows: &[Row]) -> Vec<Item> {
    rows.iter()
        .filter_map(|r| match r {
            Row::Item(item) => Some(item.clone()),
            _ => None,
        })
        .collect()
}

/// The line for one item, `width` columns wide.
fn line(cx: &Context, item: &Item, selected: bool, width: usize) -> Line<'static> {
    let model = cx.model;
    let tag = Span::styled(format!("{} ", ask_tag(model.ask_of(item))), DIM);
    let (left, right) = match item {
        Item::Question(id) => {
            let text = model.question(*id).map_or("", |q| first_line(&q.text));
            (vec![tag, Span::styled(text.to_owned(), YOU)], None)
        }
        Item::Ticket(id) => {
            let Some(t) = model.ticket(id) else {
                return Line::default();
            };
            let state = match t.status.as_str() {
                "queued" => Span::styled("queued", DIM),
                "delivering" | "delivered" => {
                    let since = t.started_at.map(|s| format!(" {}", age(cx.now, s)));
                    Span::styled(format!("working{}", since.unwrap_or_default()), WORKING)
                }
                outcome => {
                    let since = t.finished_at.map(|s| format!(" {}", age(cx.now, s)));
                    Span::styled(format!("{outcome}{}", since.unwrap_or_default()), DONE)
                }
            };
            let cook = Span::styled(format!("{} ", t.cook), BOLD);
            (
                vec![cook, tag, Span::raw(first_line(&t.text).to_owned())],
                Some(state),
            )
        }
        Item::Ask(id) => {
            let Some(a) = model.ask(*id) else {
                return Line::default();
            };
            let indent = Span::raw("  ".repeat(a.depth));
            let title = Span::raw(format!("{id} {}", a.ask.title));
            let right = if a.waiting {
                Some(Span::styled("needs you", YOU))
            } else if a.ask.state == crate::board::AskState::Done {
                Some(Span::styled("done", DONE))
            } else {
                None
            };
            (vec![indent, title], right)
        }
        _ => {
            let text = model
                .owed
                .iter()
                .find(|o| o.item == *item)
                .map(|o| owed_text(model, o, cx.now))
                .unwrap_or_default();
            (vec![tag, Span::styled(text, SOUS)], None)
        }
    };
    widgets::row(selected, left, right, width)
}

impl Layout for Basic {
    fn draw(&mut self, frame: &mut Frame, area: Rect, cx: &Context) {
        let [list, footer] =
            Split::vertical([Constraint::Fill(1), Constraint::Length(4)]).areas(area);
        let rows = rows(cx);
        let selected = self.cursor.selected(&items(&rows));
        let width = usize::from(list.width);
        let mut keep = 0;
        let mut lines = Vec::new();
        for row in &rows {
            match row {
                Row::Title(title, style) => {
                    if !lines.is_empty() {
                        lines.push(Line::default());
                    }
                    lines.push(Line::from(Span::styled(*title, style.patch(BOLD))));
                }
                Row::Empty => lines.push(Line::from(Span::styled("  nothing", DIM))),
                Row::Item(item) => {
                    let on = selected.as_ref() == Some(item);
                    if on {
                        keep = lines.len();
                    }
                    lines.push(line(cx, item, on, width));
                }
            }
        }
        widgets::scrolled(frame, list, lines, keep);
        if let Some(item) = selected {
            frame.render_widget(
                Paragraph::new(widgets::card(cx, &item))
                    .block(Block::default().borders(Borders::TOP).border_style(DIM))
                    .wrap(Wrap { trim: true }),
                footer,
            );
        }
    }

    fn key(&mut self, key: KeyEvent, cx: &Context) -> Option<Action> {
        let items = items(&rows(cx));
        let item = self.cursor.selected(&items);
        let ask = item.as_ref().and_then(|i| cx.model.ask_of(i));
        match key.code {
            KeyCode::Down | KeyCode::Char('j') => self.cursor.step(&items, 1),
            KeyCode::Up | KeyCode::Char('k') => self.cursor.step(&items, -1),
            KeyCode::Char('g') => self.cursor.select(&items, 0),
            KeyCode::Char('G') => self.cursor.select(&items, items.len().saturating_sub(1)),
            KeyCode::Enter => {
                return match item? {
                    Item::Question(q) => Some(Action::Answer(q)),
                    item => Some(ask.map_or(Action::OpenText(item), Action::OpenThread)),
                };
            }
            KeyCode::Char('a') => {
                return match item? {
                    Item::Question(q) => Some(Action::Answer(q)),
                    _ => cx
                        .model
                        .open_questions(ask?)
                        .next()
                        .map(|q| Action::Answer(q.id)),
                };
            }
            KeyCode::Char('c') => return Some(Action::Jump(item?)),
            KeyCode::Char('s') => return Some(Action::JumpToSous(ask)),
            KeyCode::Char('e') => return Some(Action::OpenExplainer(ask?)),
            KeyCode::Char('E') => return Some(Action::RefreshExplainer(ask?)),
            KeyCode::Char('m') => {
                return Some(Action::Compose {
                    ask: ask?,
                    text: String::new(),
                });
            }
            _ => {}
        }
        None
    }

    fn hint(&self) -> &'static str {
        "Enter open · a answer · m msg · c cook · s sous"
    }
}
