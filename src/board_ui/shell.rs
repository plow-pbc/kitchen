//! The live board's shell: terminal lifecycle, the event loop, and everything layouts share.
//!
//! One loop owns all state. Snapshots (from the client thread) and key presses (from a reader
//! thread) arrive on one channel, so the screen redraws as soon as either lands. The shell
//! stacks screens over the layout's main screen (an ask's thread, then an item's full text) and
//! at most one input panel over those (the answer picker or the compose line). A key goes to the
//! input panel, else the top screen, else the layout, and only then to the shell's own keys.
//!
//! A lost stream never clears the screen: the last snapshot stays up under a stale marker until
//! a fresh one arrives. Writes go straight to the supervisor and their effects come back in the
//! next snapshot, so the board never shows a change the supervisor hasn't saved.

use super::{
    Action, Context, Layout, LayoutKind,
    client::{self, Feed},
    model::{Item, Model, age},
    widgets::{self, BOLD, Cursor, DIM, STALE, YOU},
};
use crate::{
    board::{AskId, Event, Question, QuestionId, QuestionState, Reply, Via},
    protocol::Caller,
};
use anyhow::Result;
use ratatui::{
    DefaultTerminal, Frame,
    crossterm::event::{self, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    layout::{Constraint, Layout as Split},
    text::{Line, Span},
    widgets::{Paragraph, Wrap},
};
use std::{
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, RecvTimeoutError, Sender},
    thread,
    time::Duration,
};
use unicode_width::UnicodeWidthStr;

/// How often the board redraws with nothing new, so ages and the stale marker keep moving.
const TICK: Duration = Duration::from_secs(5);

pub fn run(home: &Path, by: Caller, layout: LayoutKind) -> Result<()> {
    // The first snapshot comes before the terminal changes, so a closed kitchen or a board that
    // is off ends with the command's ordinary error.
    let model = client::fetch(home)?;
    let kitchen = crate::project::read(home)
        .map(|p| p.name)
        .unwrap_or_default();
    let (tx, rx) = mpsc::channel();
    client::subscribe(home.to_path_buf(), tx.clone());
    read_keys(tx);
    let mut shell = Shell::new(home, by, kitchen, model, layout);
    let mut terminal = ratatui::init();
    let result = shell.run(&mut terminal, &rx);
    ratatui::restore();
    result
}

enum Msg {
    Feed(Feed),
    Key(KeyEvent),
    Redraw,
}
impl From<Feed> for Msg {
    fn from(feed: Feed) -> Msg {
        Msg::Feed(feed)
    }
}

fn read_keys(tx: Sender<Msg>) {
    thread::spawn(move || {
        loop {
            let msg = match event::read() {
                Ok(event::Event::Key(key)) if key.kind != KeyEventKind::Release => Msg::Key(key),
                Ok(event::Event::Resize(..)) => Msg::Redraw,
                Ok(_) => continue,
                Err(_) => return,
            };
            if tx.send(msg).is_err() {
                return;
            }
        }
    });
}

/// A screen stacked over the layout's main screen.
enum Screen {
    Thread {
        ask: AskId,
        cursor: Cursor,
    },
    Text {
        title: String,
        body: String,
        scroll: u16,
    },
}

/// An input panel over the screens.
enum Input {
    /// `choice` is a 0-based option, or the options' count for the head chef's own words.
    Answer {
        question: QuestionId,
        choice: usize,
        words: String,
    },
    Compose {
        ask: AskId,
        text: String,
    },
}

struct Stale {
    since: u64,
    why: String,
}

struct Shell {
    home: PathBuf,
    by: Caller,
    kitchen: String,
    model: Model,
    stale: Option<Stale>,
    kind: LayoutKind,
    /// One per `LayoutKind::ALL`, kept so each layout keeps its selection while another shows.
    layouts: [Box<dyn Layout>; 3],
    screens: Vec<Screen>,
    input: Option<Input>,
    toast: Option<String>,
}

impl Shell {
    fn new(home: &Path, by: Caller, kitchen: String, model: Model, kind: LayoutKind) -> Shell {
        Shell {
            home: home.to_path_buf(),
            by,
            kitchen,
            model,
            stale: None,
            kind,
            layouts: LayoutKind::ALL.map(LayoutKind::build),
            screens: Vec::new(),
            input: None,
            toast: None,
        }
    }

    fn run(&mut self, terminal: &mut DefaultTerminal, rx: &Receiver<Msg>) -> Result<()> {
        loop {
            terminal.draw(|frame| self.draw(frame))?;
            let first = match rx.recv_timeout(TICK) {
                Ok(msg) => msg,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return Ok(()),
            };
            // Everything already waiting is handled before the next draw.
            for msg in std::iter::once(first).chain(rx.try_iter()) {
                if !self.handle(msg) {
                    return Ok(());
                }
            }
        }
    }

    /// Takes in one message; false to quit.
    fn handle(&mut self, msg: Msg) -> bool {
        match msg {
            Msg::Feed(Feed::Snapshot(model)) => {
                self.model = *model;
                self.stale = None;
            }
            Msg::Feed(Feed::Lost(why)) => {
                self.stale = Some(Stale {
                    since: crate::pause::now(),
                    why,
                })
            }
            Msg::Key(key) => return self.key(key),
            Msg::Redraw => {}
        }
        true
    }

    /// Handles one key press; false to quit.
    fn key(&mut self, key: KeyEvent) -> bool {
        self.toast = None;
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            return false;
        }
        if self.input.is_some() {
            self.input_key(key);
            return true;
        }
        let now = crate::pause::now();
        let action = match self.screens.last_mut() {
            Some(Screen::Thread { ask, cursor }) => thread_key(&self.model, *ask, cursor, key),
            Some(Screen::Text { scroll, .. }) => {
                match key.code {
                    KeyCode::Down | KeyCode::Char('j') => *scroll = scroll.saturating_add(1),
                    KeyCode::Up | KeyCode::Char('k') => *scroll = scroll.saturating_sub(1),
                    KeyCode::PageDown | KeyCode::Char(' ') => *scroll = scroll.saturating_add(10),
                    KeyCode::PageUp => *scroll = scroll.saturating_sub(10),
                    _ => {}
                }
                None
            }
            None => {
                let index = self.kind as usize;
                let cx = Context {
                    model: &self.model,
                    now,
                };
                self.layouts[index].key(key, &cx)
            }
        };
        let action = action.or(match key.code {
            KeyCode::Char('L') => Some(Action::NextLayout),
            KeyCode::Esc | KeyCode::Char('q') if self.screens.pop().is_some() => None,
            KeyCode::Esc | KeyCode::Char('q') => Some(Action::Quit),
            _ => None,
        });
        if action.is_none() && self.screens.is_empty() && self.kind == LayoutKind::Lanes {
            self.toast = match key.code {
                KeyCode::Char('a') => Some("No open question here".into()),
                KeyCode::Char('m') => Some("Select an ask to message the sous".into()),
                _ => None,
            };
        }
        match action {
            Some(Action::Quit) => false,
            Some(action) => {
                self.apply(action);
                true
            }
            None => true,
        }
    }

    fn apply(&mut self, action: Action) {
        match action {
            Action::OpenThread(ask) | Action::OpenText(Item::Ask(ask)) => {
                let rows = widgets::thread_rows(&self.model, ask);
                let mut cursor = Cursor::default();
                cursor.select(&rows, rows.len().saturating_sub(1));
                self.screens.push(Screen::Thread { ask, cursor });
            }
            Action::OpenText(item) => {
                let (title, body) = self.full_text(&item);
                self.screens.push(Screen::Text {
                    title,
                    body,
                    scroll: 0,
                });
            }
            Action::Answer(question) => match self.model.question(question) {
                Some(q) if q.state == QuestionState::Open => {
                    self.input = Some(Input::Answer {
                        question,
                        choice: q.recommend - 1,
                        words: String::new(),
                    })
                }
                _ => self.toast = Some(format!("{question} is no longer open")),
            },
            Action::Compose { ask, text } => self.input = Some(Input::Compose { ask, text }),
            Action::Jump(_) | Action::OpenExplainer(_) | Action::RefreshExplainer(_) => {
                self.toast = Some("Not in this build of the board yet".into())
            }
            Action::NextLayout => {
                let index = self.kind as usize;
                self.kind = LayoutKind::ALL[(index + 1) % LayoutKind::ALL.len()];
                self.screens.clear();
                self.toast = Some(format!("Layout: {}", self.kind.name()));
            }
            Action::Quit => {}
        }
    }

    fn input_key(&mut self, key: KeyEvent) {
        let Some(input) = &mut self.input else { return };
        match (input, key.code) {
            (_, KeyCode::Esc) => self.input = None,
            (Input::Compose { text, .. }, KeyCode::Backspace) => {
                text.pop();
            }
            (Input::Compose { text, .. }, KeyCode::Char(c)) => text.push(c),
            (Input::Compose { ask, text }, KeyCode::Enter) => {
                let (ask, text) = (*ask, text.trim().to_owned());
                if text.is_empty() {
                    return;
                }
                self.send(client::message(&self.home, &self.by, ask, text), || {
                    format!("Message queued for the sous; its delivery shows in {ask}'s thread")
                });
            }
            (
                Input::Answer {
                    question,
                    choice,
                    words,
                },
                code,
            ) => {
                let options = self
                    .model
                    .question(*question)
                    .map_or(0, |q| q.options.len());
                let typing = *choice == options;
                match code {
                    KeyCode::Up => *choice = choice.saturating_sub(1),
                    KeyCode::Down => *choice = (*choice + 1).min(options),
                    KeyCode::Char('k') if !typing => *choice = choice.saturating_sub(1),
                    KeyCode::Char('j') if !typing => *choice = (*choice + 1).min(options),
                    KeyCode::Char(c @ '1'..='9') if !typing => {
                        let n = c as usize - '1' as usize;
                        if n < options {
                            *choice = n;
                        }
                    }
                    KeyCode::Char(c) => {
                        *choice = options;
                        words.push(c);
                    }
                    KeyCode::Backspace if typing => {
                        words.pop();
                    }
                    KeyCode::Enter => {
                        let reply = if typing {
                            if words.trim().is_empty() {
                                return;
                            }
                            Reply::Text(words.trim().to_owned())
                        } else {
                            Reply::Choice(*choice + 1)
                        };
                        let question = *question;
                        self.send(
                            client::answer(&self.home, &self.by, question, reply),
                            || format!("Answer to {question} sent to the sous"),
                        );
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    /// Closes the input panel when a write succeeded, and says how it went either way.
    fn send(&mut self, sent: Result<()>, done: impl FnOnce() -> String) {
        self.toast = Some(match sent {
            Ok(()) => {
                self.input = None;
                done()
            }
            Err(error) => format!("Not sent: {error:#}"),
        });
    }

    /// A title and the full text for an item's text screen.
    fn full_text(&self, item: &Item) -> (String, String) {
        let model = &self.model;
        let event = match item {
            Item::Entry(index) => model.entries.get(*index).map(|row| &row.entry.event),
            _ => None,
        };
        match (item, event) {
            (_, Some(Event::Message { from, text, .. })) => {
                let who = match from {
                    crate::board::Author::HeadChef => "You",
                    crate::board::Author::Sous => "The sous",
                };
                (format!("{who} wrote"), text.clone())
            }
            (
                _,
                Some(
                    Event::TicketQueued { ticket, .. }
                    | Event::TicketStarted { ticket, .. }
                    | Event::TicketFinished { ticket, .. }
                    | Event::ReportArrived { ticket, .. },
                ),
            )
            | (Item::Ticket(ticket), _) => self.ticket_text(ticket),
            (
                _,
                Some(
                    Event::QuestionFiled { question }
                    | Event::QuestionAnswered { question, .. }
                    | Event::QuestionWithdrawn { question, .. },
                ),
            )
            | (Item::Question(question), _) => match model.question(*question) {
                Some(q) => (format!("{} [{}]", q.id, q.ask), question_text(q)),
                None => (question.to_string(), String::new()),
            },
            (Item::Report(id), _) => match model.report(id).and_then(|r| r.ticket.clone()) {
                Some(ticket) => self.ticket_text(&ticket),
                None => {
                    let text = model.report(id).map(|r| r.text.clone()).unwrap_or_default();
                    ("Report".into(), text)
                }
            },
            (Item::Cook(name), _) => {
                let agent = model.agent(name);
                let reason = agent.and_then(|a| a.blocked.clone()).unwrap_or_default();
                let ticket = agent
                    .and_then(|a| a.active.as_deref())
                    .and_then(|t| model.ticket(t))
                    .map(|t| t.text.clone())
                    .unwrap_or_default();
                (
                    format!("{name} is blocked"),
                    format!("{reason}\n\nWorking on:\n{ticket}"),
                )
            }
            (Item::Entry(index), _) => {
                let text = model
                    .entries
                    .get(*index)
                    .map(|row| widgets::entry_text(model, row))
                    .unwrap_or_default();
                ("Thread entry".into(), text)
            }
            (Item::Ask(id), _) => (id.to_string(), String::new()),
        }
    }

    /// A ticket's text, and its report once it has one.
    fn ticket_text(&self, id: &str) -> (String, String) {
        let model = &self.model;
        let Some(t) = model.ticket(id) else {
            return (
                format!("Ticket {id}"),
                "This ticket is no longer in the kitchen.".into(),
            );
        };
        let title = format!("{} · {} · {}", t.cook, crate::state::short(&t.id), t.status);
        let report = model.entries.iter().find_map(|row| match &row.entry.event {
            Event::ReportArrived { ticket, report, .. } if ticket == &t.id => Some(report),
            _ => None,
        });
        let mut body = t.text.clone();
        if let Some(report) = report {
            let text = client::report_text(&self.home, model, report)
                .unwrap_or_else(|error| format!("{error:#}"));
            body.push_str(&format!("\n\nReport ({}):\n{text}", t.status));
        } else if let Some(report) = model.report_for(&t.id) {
            body.push_str(&format!(
                "\n\nReport ({}):\n{}",
                report.outcome, report.text
            ));
        }
        (title, body)
    }

    fn draw(&mut self, frame: &mut Frame) {
        let area = frame.area();
        let now = crate::pause::now();
        let width = usize::from(area.width);
        let panel = self.panel(width);
        let [header, body, panel_area, hint] = Split::vertical([
            Constraint::Length(1),
            Constraint::Fill(1),
            Constraint::Length(
                u16::try_from(panel.len())
                    .unwrap_or(u16::MAX)
                    .min(area.height / 2),
            ),
            Constraint::Length(1),
        ])
        .areas(area);
        frame.render_widget(Paragraph::new(self.header(width, now)), header);
        let cx = Context {
            model: &self.model,
            now,
        };
        let hint_text = match self.screens.last_mut() {
            Some(Screen::Thread { ask, cursor }) => {
                let rows = widgets::thread_rows(cx.model, *ask);
                let selected = cursor.resolve(&rows).map(|i| match rows[i] {
                    Item::Entry(index) => index,
                    _ => unreachable!("thread rows are entries"),
                });
                widgets::draw_thread(frame, body, &cx, *ask, selected);
                "j/k move · Enter open · m message · a answer · Esc back"
            }
            Some(Screen::Text {
                title,
                body: text,
                scroll,
            }) => {
                let mut lines = vec![
                    Line::from(Span::styled(title.clone(), BOLD)),
                    Line::default(),
                ];
                lines.extend(text.lines().map(|l| Line::raw(l.to_owned())));
                let last = u16::try_from(lines.len())
                    .unwrap_or(u16::MAX)
                    .saturating_sub(1);
                *scroll = (*scroll).min(last);
                frame.render_widget(
                    Paragraph::new(lines)
                        .wrap(Wrap { trim: false })
                        .scroll((*scroll, 0)),
                    body,
                );
                "j/k scroll · Esc back"
            }
            None => {
                let index = self.kind as usize;
                self.layouts[index].draw(frame, body, &cx);
                self.layouts[index].hint()
            }
        };
        frame.render_widget(Paragraph::new(panel), panel_area);
        let hint_text = match (&self.input, self.screens.is_empty()) {
            (Some(Input::Answer { .. }), _) => {
                "j/k pick · or type · Enter send · Esc cancel".to_owned()
            }
            (Some(Input::Compose { .. }), _) => "Enter send · Esc cancel".to_owned(),
            (None, true) => format!("{hint_text} · L layout · q quit"),
            (None, false) => hint_text.to_owned(),
        };
        let hint_line = match &self.toast {
            Some(toast) => Span::styled(widgets::truncate(toast, width), YOU),
            None => Span::styled(widgets::truncate(&hint_text, width), DIM),
        };
        frame.render_widget(Paragraph::new(Line::from(hint_line)), hint);
    }

    fn header(&self, width: usize, now: u64) -> Line<'static> {
        let title = if self.kitchen.is_empty() {
            "kitchen board".to_owned()
        } else {
            format!("kitchen board · {}", self.kitchen)
        };
        let (right, style) = match &self.stale {
            Some(stale) => (
                format!(
                    "STALE since {} · reconnecting: {}",
                    match age(now, stale.since).as_str() {
                        "now" => "just now".to_owned(),
                        ago => format!("{ago} ago"),
                    },
                    stale.why
                ),
                STALE,
            ),
            None => (self.kind.name().to_owned(), DIM),
        };
        let title_width = title.width();
        let right = widgets::truncate(&right, width.saturating_sub(title_width + 2).max(12));
        let gap = width.saturating_sub(title_width + right.width());
        Line::from(vec![
            Span::styled(title, BOLD),
            Span::raw(" ".repeat(gap.max(1))),
            Span::styled(right, style),
        ])
    }

    /// The open input panel's lines, or none.
    fn panel(&self, width: usize) -> Vec<Line<'static>> {
        let rule = |title: String| {
            let title = widgets::truncate(&format!("── {title} "), width);
            let fill = width.saturating_sub(title.chars().count());
            Line::from(Span::styled(format!("{title}{}", "─".repeat(fill)), DIM))
        };
        match &self.input {
            None => Vec::new(),
            Some(Input::Compose { ask, text }) => {
                let title = self
                    .model
                    .ask(*ask)
                    .map(|a| a.ask.title.clone())
                    .unwrap_or_default();
                vec![
                    rule(format!("Message the sous about {ask} {title}")),
                    Line::from(vec![
                        Span::styled("› ", YOU),
                        Span::raw(tail(text, width.saturating_sub(3))),
                        Span::styled("▏", YOU),
                    ]),
                ]
            }
            Some(Input::Answer {
                question,
                choice,
                words,
            }) => {
                let Some(q) = self.model.question(*question) else {
                    return Vec::new();
                };
                let mut lines = vec![rule(format!("{} [{}]", q.id, q.ask))];
                for line in super::digest::wrap(&q.text, width, 2, 2)
                    .into_iter()
                    .take(3)
                {
                    lines.push(Line::from(Span::styled(format!("  {line}"), BOLD)));
                }
                for (n, option) in q.options.iter().enumerate() {
                    let on = *choice == n;
                    let recommended = if n + 1 == q.recommend {
                        " (recommended)"
                    } else {
                        ""
                    };
                    let style = if on {
                        widgets::SELECTED
                    } else {
                        ratatui::style::Style::new()
                    };
                    lines.push(
                        widgets::row(
                            on,
                            vec![
                                Span::styled(format!("{} ", n + 1), YOU),
                                Span::styled(option.label.clone(), BOLD),
                                Span::styled(recommended, YOU),
                            ],
                            None,
                            width,
                        )
                        .style(style),
                    );
                    lines.push(
                        Line::from(Span::styled(
                            widgets::truncate(&format!("    {}", option.reason), width),
                            DIM,
                        ))
                        .style(style),
                    );
                }
                let typing = *choice == q.options.len();
                let words = if words.is_empty() && !typing {
                    Span::styled("type to answer in your own words", DIM)
                } else {
                    Span::raw(tail(words, width.saturating_sub(4)))
                };
                lines.push(widgets::row(typing, vec![words], None, width));
                lines
            }
        }
    }
}

/// The keys of a thread screen.
fn thread_key(model: &Model, ask: AskId, cursor: &mut Cursor, key: KeyEvent) -> Option<Action> {
    let rows = widgets::thread_rows(model, ask);
    match key.code {
        KeyCode::Down | KeyCode::Char('j') => cursor.step(&rows, 1),
        KeyCode::Up | KeyCode::Char('k') => cursor.step(&rows, -1),
        KeyCode::Char('g') => cursor.select(&rows, 0),
        KeyCode::Char('G') => cursor.select(&rows, rows.len().saturating_sub(1)),
        KeyCode::Enter => {
            let item = cursor.selected(&rows)?;
            // An open question's entry answers it; every other entry shows its full text.
            let open = match &item {
                Item::Entry(index) => match model.entries.get(*index).map(|r| &r.entry.event) {
                    Some(Event::QuestionFiled { question }) => model
                        .question(*question)
                        .filter(|q| q.state == QuestionState::Open),
                    _ => None,
                },
                _ => None,
            };
            return Some(open.map_or(Action::OpenText(item), |q| Action::Answer(q.id)));
        }
        KeyCode::Char('m') => {
            return Some(Action::Compose {
                ask,
                text: String::new(),
            });
        }
        KeyCode::Char('a') => {
            return model
                .open_questions(ask)
                .next()
                .map(|q| Action::Answer(q.id));
        }
        _ => {}
    }
    None
}

/// A question, its options and what became of it, as text.
fn question_text(q: &Question) -> String {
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

/// The end of `text` that fits `width` columns, so the cursor stays in view while typing.
fn tail(text: &str, width: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    let start = chars.len().saturating_sub(width);
    chars[start..].iter().collect()
}

#[cfg(test)]
mod tests {
    use super::super::model::tests::{model, state};
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    fn shell() -> Shell {
        let model = model(&state());
        Shell::new(
            Path::new("/nonexistent"),
            Caller::HeadChef,
            "test".into(),
            model,
            LayoutKind::Lanes,
        )
    }

    fn screen(shell: &mut Shell, width: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, 30)).unwrap();
        terminal.draw(|frame| shell.draw(frame)).unwrap();
        let buffer = terminal.backend().buffer();
        (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn press(shell: &mut Shell, code: KeyCode) -> bool {
        shell.handle(Msg::Key(KeyEvent::from(code)))
    }

    #[test]
    fn the_live_board_fits_sixty_columns_and_names_every_rows_ask() {
        let text = screen(&mut shell(), 60);
        for want in [
            "kitchen board · test",
            "\nYou ",
            "[A1] Ship today, or wait for review?",
            "\nSous owes ",
            "[A2] eng's report (completed) is unread",
            "[A1] qa · Check the fix",
            "Tab asks · ↵ open · a answer · m message · L layout · q quit",
        ] {
            assert!(text.contains(want), "missing {want:?} in\n{text}");
        }
        assert!(!text.contains("Old idea"), "dropped asks are folded away");
    }

    #[test]
    fn the_ranked_tree_shares_the_wide_screen_and_is_a_tab_away_at_sixty() {
        let mut shell = shell();
        let wide = screen(&mut shell, 120);
        assert!(wide.contains("Asks by priority"));
        assert!(wide.contains("[A2] Add a test"));
        assert!(!wide.contains("Old idea"));
        assert!(!screen(&mut shell, 60).contains("Asks by priority"));

        press(&mut shell, KeyCode::Down);
        press(&mut shell, KeyCode::Tab);
        let narrow = screen(&mut shell, 60);
        assert!(narrow.contains("› [A1] Fix the login bug"));
        assert!(narrow.contains("    [A2] Add a test"));
        assert!(narrow.contains("    Ship today, or wait for review?"));
        assert!(!narrow.contains("[A1] Ship today"));
        assert!(narrow.contains("Waiting on you: a to answer"));
        press(&mut shell, KeyCode::Down);
        press(&mut shell, KeyCode::Enter);
        assert!(screen(&mut shell, 60).contains("── Q1 [A1]"));
        press(&mut shell, KeyCode::Esc);
        assert!(!narrow.contains("\nSous "));
        press(&mut shell, KeyCode::Tab);
        assert!(screen(&mut shell, 60).contains("› [A2] eng's report"));

        press(&mut shell, KeyCode::Enter);
        assert!(screen(&mut shell, 60).contains("A2 Add a test"));
    }

    #[test]
    fn the_ask_tree_shows_owed_work_even_without_a_head_chef_message() {
        let mut shell = shell();
        let ask = AskId(2);
        shell
            .model
            .asks
            .iter_mut()
            .find(|row| row.ask.id == ask)
            .unwrap()
            .owed = false;
        shell
            .model
            .owed
            .retain(|owed| matches!(owed.item, Item::Report(_)));
        assert!(shell.model.owed.iter().any(|owed| owed.ask == Some(ask)));
        let text = screen(&mut shell, 120);
        assert!(
            text.lines()
                .any(|line| line.contains("[A2] Add a test") && line.contains("needs sous")),
            "{text}"
        );
    }

    #[test]
    fn a_long_wrapped_ask_card_marks_overflow() {
        let mut shell = shell();
        shell.model.asks[0].ask.title = "Long ask title ".repeat(24);
        press(&mut shell, KeyCode::Tab);
        let text = screen(&mut shell, 60);
        let lines: Vec<_> = text.lines().collect();
        assert!(lines[24].starts_with('─'));
        assert!(lines[28].starts_with("title") || lines[28].starts_with("Long"));
        assert!(lines[28].ends_with('…'), "{text}");
    }

    #[test]
    fn lanes_explains_when_answer_and_message_have_no_target() {
        let mut shell = shell();
        shell.model = Model::default();
        press(&mut shell, KeyCode::Char('a'));
        assert!(screen(&mut shell, 60).contains("No open question here"));
        press(&mut shell, KeyCode::Char('m'));
        assert!(screen(&mut shell, 60).contains("Select an ask to message the sous"));
    }

    #[test]
    fn a_lost_stream_marks_the_board_stale_until_a_fresh_snapshot() {
        let mut shell = shell();
        shell.handle(Msg::Feed(Feed::Lost("supervisor gone".into())));
        let text = screen(&mut shell, 60);
        assert!(text.contains("STALE since just now · reconnec"), "{text}");
        assert!(text.contains("Ship today"), "the last snapshot stays up");
        shell.handle(Msg::Feed(Feed::Snapshot(Box::new(model(&state())))));
        assert!(!screen(&mut shell, 60).contains("STALE"));
    }

    #[test]
    fn a_question_opens_the_picker_on_the_recommended_option() {
        let mut shell = shell();
        press(&mut shell, KeyCode::Enter);
        let text = screen(&mut shell, 60);
        assert!(text.contains("── Q1 [A1]"), "{text}");
        assert!(text.contains("› 1 Ship today (recommended)"), "{text}");
        assert!(text.contains("Enter send · Esc cancel"), "{text}");
        // A letter moves to the head chef's own words, where j and k are letters too.
        for c in "ok jk".chars() {
            press(&mut shell, KeyCode::Char(c));
        }
        assert!(screen(&mut shell, 60).contains("› ok jk"));
        press(&mut shell, KeyCode::Esc);
        assert!(shell.input.is_none());
        assert!(
            !press(&mut shell, KeyCode::Char('q')),
            "q quits the main screen"
        );
    }

    #[test]
    fn a_thread_drills_down_to_full_text_and_back() {
        let mut shell = shell();
        shell.apply(Action::OpenThread(AskId(2)));
        let text = screen(&mut shell, 60);
        assert!(text.contains("A2 Add a test"), "{text}");
        assert!(text.contains("eng finished (completed): Write a"), "{text}");
        assert!(text.contains("You: Then fix it"), "{text}");
        assert!(
            !text.contains("sous queued"),
            "a message's own ticket is not a second row"
        );
        assert!(text.contains("delivered"), "{text}");
        press(&mut shell, KeyCode::Enter);
        assert!(screen(&mut shell, 60).contains("You wrote"));
        press(&mut shell, KeyCode::Esc);
        assert!(screen(&mut shell, 60).contains("You: Then fix it"));
        press(&mut shell, KeyCode::Char('m'));
        assert!(screen(&mut shell, 60).contains("Message the sous about A2"));
        press(&mut shell, KeyCode::Esc);
        assert!(
            press(&mut shell, KeyCode::Esc),
            "Esc leaves the thread, not the board"
        );
        assert!(screen(&mut shell, 60).contains("\nYou "));
    }
}
