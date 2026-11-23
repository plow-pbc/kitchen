//! The live board's shell: terminal lifecycle, the event loop, and the screens over the tree.
//!
//! One loop owns all state. It polls the terminal for keys and takes snapshots from the client
//! thread's channel between polls, so the screen redraws soon after either lands. Only this
//! loop reads the terminal, so an inline jump can hand it to an agent's viewer and take it back
//! without a reader thread stealing keys meanwhile. The shell
//! stacks screens over the tree (an ask's thread, then an item's full text) and
//! at most one input panel over those (the answer picker or the compose line). A key goes to the
//! input panel, else the top screen, else the tree, and only then to the shell's own keys.
//!
//! A lost stream never clears the screen: the last snapshot stays up under a stale marker until
//! a fresh one arrives. Requests go to the supervisor through the worker, so the screen keeps
//! drawing while one waits; their effects come back in the next snapshot, so the board never
//! shows a change the supervisor hasn't saved.

use super::{
    Action, Context,
    client::{self, Feed, Mailbox},
    jump::{Jumped, Tag, Target},
    keys::Keys,
    model::{Item, Model, age, plain_line},
    tree::{Selected, Tree},
    widgets::{self, BOLD, Cursor, DIM, STALE, YOU},
    worker::{Done, Job, Worker},
};
use crate::{
    board::{AskId, Event, Question, QuestionId, QuestionState, Reply},
    protocol::Caller,
};
use anyhow::Result;
use ratatui::{
    DefaultTerminal, Frame,
    crossterm::event::{self, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    layout::{Constraint, Layout as Split},
    text::{Line, Span},
    widgets::Paragraph,
};
use std::{
    collections::BTreeMap,
    path::Path,
    time::{Duration, Instant},
};
use unicode_width::UnicodeWidthStr;

/// How often the board redraws with nothing new, so ages and the stale marker keep moving.
const TICK: Duration = Duration::from_secs(5);
/// Stands in a text screen for a report still being fetched.
const LOADING: &str = super::detail::FETCHING;
/// How much of the chosen option's label must show for Enter to send it.
const LABEL_SEEN: usize = 3;
/// The shell's own keys, added to the tree's hint where they fit, the shorter form if only that
/// does.
const SHELL_KEYS: [&str; 2] = [" · / find · q quit", " · q quit"];
/// The longest a new snapshot waits for the next key to end the board's wait.
const POLL: Duration = Duration::from_millis(20);

pub fn run(home: &Path, by: Caller, rex: Option<String>, select: Option<String>) -> Result<()> {
    // The first snapshot comes before the terminal changes, so a closed kitchen or a board that
    // is off ends with the command's ordinary error.
    let model = client::fetch(home)?;
    let kitchen = crate::project::read(home)
        .map(|p| p.name)
        .unwrap_or_default();
    let inbox = Mailbox::default();
    client::subscribe(home.to_path_buf(), inbox.clone());
    // Viewers an earlier board left behind, crashed or halfway set up, go first.
    let sweep = home.to_path_buf();
    std::thread::spawn(move || client::sweep_views(&sweep));
    let mut shell = Shell::new(home, by, kitchen, model, rex);
    // SIGTERM, SIGINT and SIGHUP end the loop like q does, so the terminal is put back.
    crate::platform::watch_termination()?;
    let mut terminal = ratatui::init();
    let result = shell.run(&mut terminal, &inbox, select);
    ratatui::restore();
    // And any this board's own viewers left, on the way out.
    let _ = client::sweep_views(home);
    result
}

enum Msg {
    Feed(Feed),
    Key(KeyEvent),
}
impl From<Feed> for Msg {
    fn from(feed: Feed) -> Msg {
        Msg::Feed(feed)
    }
}

/// A screen stacked over the tree.
enum Screen {
    Thread {
        ask: AskId,
        cursor: Cursor,
    },
    Text {
        title: String,
        body: String,
        scroll: u16,
        /// The ticket whose report is still being fetched into `body`.
        waiting: Option<String>,
    },
}

/// An input panel over the screens.
enum Input {
    /// `choice` is a 0-based option, or the options' count for the "Write an answer" row.
    Answer {
        question: QuestionId,
        choice: usize,
        words: String,
        /// Typing on the "Write an answer" row, where every key is text.
        editing: bool,
        /// The request sent from this panel and still waiting for the supervisor's answer.
        pending: Option<u64>,
    },
    /// The ID to jump to, as typed.
    Find { text: String },
    Compose {
        ask: AskId,
        text: String,
        /// Kept across retries, so the supervisor posts the message once.
        request_id: String,
        pending: Option<u64>,
    },
}

struct Stale {
    since: u64,
    why: String,
}

struct Shell {
    kitchen: String,
    model: Model,
    stale: Option<Stale>,
    tree: Tree,
    screens: Vec<Screen>,
    input: Option<Input>,
    toast: Option<String>,
    worker: Worker,
    /// Requests sent from input panels so far, so each result finds the panel that sent it.
    ops: u64,
    /// Whether the last frame showed the picker's chosen option, which Enter would send.
    choice_shown: bool,
    /// A viewer to run in the board's own terminal before the next draw.
    inline: Option<Jumped>,
    /// Where the inline viewer's helper reaches the supervisor.
    home: std::path::PathBuf,
    by: Caller,
    /// Report texts fetched from the kitchen's history, by report ID, for detail panes.
    fetched: BTreeMap<String, String>,
    /// The report being fetched for a detail pane; one at a time, so the head chef's own
    /// requests always find room in the worker's queue.
    fetching: Option<String>,
    /// The detail pane's report whose fetch failed, and why; never cached, so it is fetched
    /// again once the pane moves to another row and back, or the board reconnects.
    fetch_error: Option<(String, String)>,
}

/// Waits for the viewer's process `child` to exit. Once `stop` says the board was asked to end,
/// `end` closes the viewer, and the process is killed if that hasn't ended it, so a signal ends
/// the board while it shows an agent too.
fn wait_for_viewer(
    mut child: std::process::Child,
    stop: impl Fn() -> bool,
    end: impl FnOnce(),
) -> std::io::Result<std::process::ExitStatus> {
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if stop() {
            end();
            let _ = child.kill();
            return child.wait();
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// What a failed send says: a refusal did nothing and would be refused again, so it gives the
/// reason first and no retry; any other failure may have lost only the answer, so what to do
/// comes before the cause, where a narrow board's toast still shows it. `retry` is whether the
/// panel is still open to send again.
fn failed(error: &anyhow::Error, retry: bool) -> String {
    match error.downcast_ref::<crate::protocol::Refusal>() {
        Some(refusal) => {
            let why = refusal.0.strip_prefix("Refused: ").unwrap_or(&refusal.0);
            format!("Not sent: {why}")
        }
        None if retry => {
            format!("Could not confirm the send. Press Enter to retry. Cause: {error:#}")
        }
        None => format!("Could not confirm the send. Check the ask's thread. Cause: {error:#}"),
    }
}

impl Shell {
    fn new(home: &Path, by: Caller, kitchen: String, model: Model, rex: Option<String>) -> Shell {
        Shell {
            kitchen: plain_line(&kitchen),
            model,
            stale: None,
            tree: Tree::default(),
            screens: Vec::new(),
            input: None,
            toast: None,
            worker: Worker::start(home.to_path_buf(), by.clone(), rex),
            ops: 0,
            choice_shown: false,
            inline: None,
            home: home.to_path_buf(),
            by: by.clone(),
            fetched: BTreeMap::new(),
            fetching: None,
            fetch_error: None,
        }
    }

    fn run(
        &mut self,
        terminal: &mut DefaultTerminal,
        inbox: &Mailbox,
        select: Option<String>,
    ) -> Result<()> {
        let keys = Keys::start()?;
        let mut drawn = Instant::now();
        terminal.draw(|frame| self.draw(frame))?;
        // After the first frame, so the tree knows how wide it is.
        if let Some(id) = select {
            self.go_to(&id);
            terminal.draw(|frame| self.draw(frame))?;
        }
        loop {
            if crate::platform::termination_requested() {
                return Ok(());
            }
            // The terminal gone ends the board here, whatever its reader is doing.
            let Some(events) = keys.next(POLL) else {
                return Ok(());
            };
            let mut changed = false;
            for event in events {
                // Resizes and other events only need the redraw.
                if let event::Event::Key(key) = event
                    && key.kind != KeyEventKind::Release
                    && !self.handle(Msg::Key(key))
                {
                    return Ok(());
                }
                changed = true;
            }
            let feeds = inbox
                .lock()
                .expect("invariant: no panic holds the inbox lock")
                .take();
            for feed in feeds {
                self.handle(Msg::Feed(feed));
                changed = true;
            }
            for done in self.worker.done() {
                self.finish(done);
                changed = true;
            }
            if let Some(Jumped::Inline {
                command,
                viewer,
                ask,
            }) = self.inline.take()
            {
                self.run_inline(terminal, &keys, &command, viewer, ask);
                changed = true;
            }
            if changed || drawn.elapsed() >= TICK {
                terminal.draw(|frame| self.draw(frame))?;
                drawn = Instant::now();
            }
        }
    }

    /// Gives the terminal to `command`, the viewer `viewer`, until it exits, then takes it back
    /// and ends the viewer. With `ask`, a helper asks for its tag once the viewer shows the sous.
    fn run_inline(
        &mut self,
        terminal: &mut DefaultTerminal,
        keys: &Keys,
        command: &[String],
        viewer: String,
        ask: Option<super::jump::Tag>,
    ) {
        // The viewer reads the terminal now; the board's reader must not take its keys.
        if !keys.pause() {
            let _ = client::end_view(&self.home, &viewer);
            self.say("The terminal is not answering; the agent's screen was not opened");
            return;
        }
        ratatui::restore();
        // The viewer draws on the terminal it reads; what it prints on the way out, as tmux's
        // "[detached …]", would stay in the head chef's terminal after the board quits.
        let child = std::process::Command::new(&command[0])
            .args(&command[1..])
            .stdout(std::process::Stdio::null())
            .spawn();
        let ask = ask.filter(|_| child.is_ok());
        let tag = ask.clone().map(|tag| {
            let (home, by, viewer) = (self.home.clone(), self.by.clone(), viewer.clone());
            let ask = tag.ask;
            let (sent, typed) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = sent.send(client::tag_when_viewing(&home, &by, &tag, &viewer));
            });
            (ask, typed)
        });
        let home = self.home.clone();
        let status = child.and_then(|child| {
            wait_for_viewer(child, crate::platform::termination_requested, || {
                let _ = client::end_view(&home, &viewer);
            })
        });
        *terminal = ratatui::init();
        keys.resume();
        // The helper gives up on its own once the viewer has had time to arrive.
        let tag = tag.map(|(ask, tag)| (ask, tag.recv().unwrap_or(Ok(client::Tagged::NotTyped))));
        self.viewer_closed(viewer, status, tag, ask);
    }

    /// Ends viewer `viewer` and says how the jump went. The end is asked for here, not through
    /// the request queue, so a full queue can never keep a viewer alive; it takes a moment at
    /// most, and a viewer it misses is swept when a board starts or quits.
    fn viewer_closed(
        &mut self,
        viewer: String,
        status: std::io::Result<std::process::ExitStatus>,
        tag: Option<(AskId, Result<client::Tagged>)>,
        ask: Option<super::jump::Tag>,
    ) {
        let ended = client::end_view(&self.home, &viewer);
        let said = match (status, tag) {
            (Err(error), _) => format!("Could not open the agent's screen: {error}"),
            (Ok(status), tag) if !status.success() => {
                let left = match (tag, ask) {
                    (Some((_, Ok(client::Tagged::Typed))), Some(tag)) => {
                        format!("; [{}] is still typed in the sous's input", tag.ask)
                    }
                    (Some((_, Ok(client::Tagged::Unsure(_)) | Err(_))), Some(tag)) => {
                        format!("; [{}] may be typed in the sous's input", tag.ask)
                    }
                    _ => String::new(),
                };
                format!("The agent's screen closed with an error ({status}){left}")
            }
            (Ok(_), Some((ask, result))) => super::jump::tagged(ask, result),
            (Ok(_), None) => "Back on the board".into(),
        };
        match ended {
            Ok(()) => self.say(said),
            Err(error) => self.say(format!("{said}; its viewer was not closed: {error:#}")),
        }
    }

    /// Takes in one message; false to quit.
    fn handle(&mut self, msg: Msg) -> bool {
        match msg {
            Msg::Feed(Feed::Snapshot(model)) => {
                // Another board's IDs name other records, so nothing held from this one stays.
                if model.history != self.model.history {
                    self.screens.clear();
                    self.input = None;
                    self.tree = Tree::default();
                    self.say("The kitchen was opened afresh; the board starts over");
                }
                if self.stale.is_some() {
                    self.fetch_error = None;
                }
                self.model = *model;
                self.stale = None;
            }
            Msg::Feed(Feed::Lost(why)) => {
                self.stale = Some(Stale {
                    since: crate::pause::now(),
                    why: plain_line(&why),
                })
            }
            Msg::Key(key) => return self.key(key),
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
                let cx = Context {
                    model: &self.model,
                    now,
                    fetched: &self.fetched,
                    fetch_error: self.fetch_error.as_ref(),
                };
                self.tree.key(key, &cx)
            }
        };
        let action = action.or_else(|| match key.code {
            KeyCode::Esc | KeyCode::Char('q') if self.screens.pop().is_some() => None,
            KeyCode::Esc | KeyCode::Char('q') => Some(Action::Quit),
            _ => None,
        });
        let action = action.or_else(|| match key.code {
            KeyCode::Char('/') => {
                self.input = Some(Input::Find {
                    text: String::new(),
                });
                Some(Action::KeyHandled)
            }
            _ => None,
        });
        if action.is_none() && self.screens.is_empty() {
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
                let rows = super::history::rows(&self.model, ask);
                let mut cursor = Cursor::default();
                cursor.select(&rows, rows.len().saturating_sub(1));
                self.screens.push(Screen::Thread { ask, cursor });
            }
            Action::OpenText(item) => {
                let (title, body, report) = self.full_text(&item);
                let waiting = report.and_then(|(ticket, report)| {
                    let job = Job::Report {
                        ticket: ticket.clone(),
                        report,
                    };
                    self.worker.send(job).ok().map(|()| ticket)
                });
                self.screens.push(Screen::Text {
                    title,
                    body,
                    scroll: 0,
                    waiting,
                });
            }
            Action::Answer(question) => match self.model.question(question) {
                Some(q) if q.state == QuestionState::Open => {
                    self.input = Some(Input::Answer {
                        question,
                        choice: q.recommend - 1,
                        words: String::new(),
                        editing: false,
                        pending: None,
                    })
                }
                _ => self.say(format!("{question} is no longer open")),
            },
            Action::Compose { ask, text } => {
                self.input = Some(Input::Compose {
                    ask,
                    text,
                    request_id: uuid::Uuid::new_v4().simple().to_string(),
                    pending: None,
                })
            }
            Action::Jump(item) => match super::jump::agent_for(&self.model, &item) {
                Ok(agent) => self.jump(Target::Agent(agent)),
                Err(error) => self.say(format!("{error:#}")),
            },
            Action::JumpToSous(ask) => {
                let history = self.model.history.clone();
                self.jump(Target::Sous(ask.map(|ask| Tag { ask, history })));
            }
            Action::OpenExplainer(ask) => {
                match self.model.ask(ask).and_then(|a| a.ask.explainer.as_ref()) {
                    Some(explainer) => {
                        let job = Job::OpenExplainer(explainer.link.clone());
                        if let Err(why) = self.worker.send(job) {
                            self.say(why);
                        }
                    }
                    None => self.say(format!("{ask} has no explainer yet")),
                }
            }
            Action::RefreshExplainer(ask) => {
                if self
                    .model
                    .ask(ask)
                    .is_some_and(|a| a.ask.explainer.is_none())
                {
                    self.say(format!("{ask} has no explainer to refresh"));
                } else if let Err(why) = self.worker.send(Job::RefreshExplainer {
                    ask,
                    history: self.model.history.clone(),
                }) {
                    self.say(why);
                }
            }
            Action::KeyHandled | Action::Quit => {}
        }
    }

    fn input_key(&mut self, key: KeyEvent) {
        if let Some(Input::Find { text }) = &mut self.input {
            match key.code {
                KeyCode::Esc => self.input = None,
                KeyCode::Backspace => {
                    text.pop();
                }
                KeyCode::Char(c) => text.push(c),
                KeyCode::Enter => {
                    let id = std::mem::take(text);
                    self.input = None;
                    self.go_to(&id);
                }
                _ => {}
            }
            return;
        }
        let Some(input) = &mut self.input else { return };
        match (input, key.code) {
            (Input::Answer { editing, .. }, KeyCode::Esc) if *editing => *editing = false,
            (_, KeyCode::Esc) => self.input = None,
            // Waiting for the supervisor: nothing changes until it answers.
            (
                Input::Compose {
                    pending: Some(_), ..
                }
                | Input::Answer {
                    pending: Some(_), ..
                },
                _,
            ) => {}
            (Input::Compose { text, .. }, KeyCode::Backspace) => {
                text.pop();
            }
            (Input::Compose { text, .. }, KeyCode::Char(c)) => text.push(c),
            (
                Input::Compose {
                    ask,
                    text,
                    request_id,
                    pending,
                },
                KeyCode::Enter,
            ) => {
                if text.trim().is_empty() {
                    return;
                }
                self.ops += 1;
                let job = Job::Message {
                    op: self.ops,
                    history: self.model.history.clone(),
                    ask: *ask,
                    text: text.trim().to_owned(),
                    request_id: request_id.clone(),
                };
                match self.worker.send(job) {
                    Ok(()) => *pending = Some(self.ops),
                    Err(why) => self.say(why),
                }
            }
            (
                Input::Answer {
                    question,
                    choice,
                    words,
                    editing,
                    pending,
                },
                code,
            ) => {
                let options = self
                    .model
                    .question(*question)
                    .map_or(0, |q| q.options.len());
                let reply = match (*editing, code) {
                    (true, KeyCode::Char(c)) => {
                        words.push(c);
                        None
                    }
                    (true, KeyCode::Backspace) => {
                        words.pop();
                        None
                    }
                    (true, KeyCode::Enter) => {
                        (!words.trim().is_empty()).then(|| Reply::Text(words.trim().to_owned()))
                    }
                    (false, KeyCode::Up | KeyCode::Char('k')) => {
                        *choice = choice.saturating_sub(1);
                        None
                    }
                    (false, KeyCode::Down | KeyCode::Char('j')) => {
                        *choice = (*choice + 1).min(options);
                        None
                    }
                    (false, KeyCode::Char(c @ '1'..='9')) => {
                        let n = c as usize - '1' as usize;
                        if n < options {
                            *choice = n;
                        }
                        None
                    }
                    (false, KeyCode::Enter) if *choice == options => {
                        *editing = true;
                        None
                    }
                    (false, KeyCode::Enter) => Some(Reply::Choice(*choice + 1)),
                    _ => None,
                };
                // Enter never sends an option the head chef couldn't see.
                let reply = match reply {
                    Some(_) if !self.choice_shown => {
                        self.say("Make the terminal larger to see the option you'd send");
                        return;
                    }
                    reply => reply,
                };
                if let Some(reply) = reply {
                    self.ops += 1;
                    let job = Job::Answer {
                        op: self.ops,
                        history: self.model.history.clone(),
                        question: *question,
                        reply,
                    };
                    match self.worker.send(job) {
                        Ok(()) => *pending = Some(self.ops),
                        Err(why) => self.say(why),
                    }
                }
            }
            _ => {}
        }
    }

    fn jump(&mut self, target: Target) {
        if let Err(why) = self.worker.send(Job::Jump(target)) {
            self.say(why);
        }
    }

    /// Takes in a request's result. A failed write keeps its panel open, unchanged, to retry.
    fn finish(&mut self, done: Done) {
        match done {
            Done::Answered(op, question, result) => {
                self.sent(
                    op,
                    result,
                    format!("Answer to {question} saved and queued for the sous"),
                );
            }
            Done::Messaged(op, ask, result) => {
                let done = format!(
                    "Message saved and queued for the sous; its delivery shows in {ask}'s thread"
                );
                self.sent(op, result, done);
            }
            Done::Jumped(Ok(inline @ Jumped::Inline { .. })) => self.inline = Some(inline),
            Done::Jumped(Ok(Jumped::Elsewhere(said))) | Done::Note(said) => self.say(said),
            // A refusal already leads with what to do instead.
            Done::Jumped(Err(error)) => self.say(format!("{error:#}")),
            Done::Opened(Ok(())) => self.say("The explainer is open in your browser"),
            Done::Opened(Err(error)) => self.say(format!("Can't open the explainer: {error:#}")),
            Done::Refreshed(ask, Ok(())) => {
                self.say(format!("Refresh of {ask}'s explainer queued for the sous"))
            }
            Done::Refreshed(_, Err(error)) => self.say(failed(&error, false)),
            Done::Report {
                ticket,
                report,
                text,
            } => {
                if self.fetching.as_deref() == Some(report.as_str()) {
                    self.fetching = None;
                }
                // The text, or the error in its place, comes from outside the board.
                let text = match text {
                    Ok(text) => {
                        let text = super::model::plain(&text);
                        self.fetched.insert(report, text.clone());
                        text
                    }
                    Err(error) => {
                        let error = super::model::plain(&error);
                        self.fetch_error = Some((report, error.clone()));
                        error
                    }
                };
                for screen in &mut self.screens {
                    if let Screen::Text { body, waiting, .. } = screen
                        && waiting.as_deref() == Some(ticket.as_str())
                    {
                        *body = body.replace(LOADING, &text);
                        *waiting = None;
                    }
                }
            }
        }
    }

    /// Shows `text` on the hint line until the next key. It may carry an error from elsewhere,
    /// so it is made one plain line first.
    fn say(&mut self, text: impl AsRef<str>) {
        self.toast = Some(plain_line(text.as_ref()));
    }

    /// Selects the item named by `id` in the tree, with its full detail on screen: beside its
    /// beside the tree when it shows it there, else on the item's own screen over the board.
    fn go_to(&mut self, id: &str) {
        let item = match self.find(id) {
            Ok(item) => item,
            Err(why) => return self.say(why),
        };
        self.screens.clear();
        let now = crate::pause::now();
        let cx = Context {
            model: &self.model,
            now,
            fetched: &self.fetched,
            fetch_error: self.fetch_error.as_ref(),
        };
        let selected = self.tree.jump_to(&item, &cx);
        if selected != Selected::WithDetail {
            self.apply(Action::OpenText(item.clone()));
        }
        self.say(widgets::label(&self.model, &item));
    }

    /// The item an ID names: `Q6`, `A3` (brackets allowed), or the first four characters or
    /// more of a ticket or report ID. A head-chef message's ticket names the message's row.
    fn find(&self, id: &str) -> Result<Item, String> {
        let id = id.trim().trim_start_matches('[').trim_end_matches(']');
        let model = &self.model;
        if id.is_empty() {
            return Err("Type an ask, question, ticket or report ID, such as A3 or Q6".into());
        }
        let question = id.parse::<QuestionId>().ok();
        let ask = id.parse::<AskId>().ok();
        let mut found: Vec<Item> = Vec::new();
        found.extend(
            question
                .filter(|q| model.question(*q).is_some())
                .map(Item::Question),
        );
        found.extend(ask.filter(|a| model.ask(*a).is_some()).map(Item::Ask));
        // A hex ID such as a1234567 also reads as an ask, so tickets are always looked up too.
        let lower = id.to_lowercase();
        if lower.len() >= 4 {
            for t in model.tickets.iter().filter(|t| t.id.starts_with(&lower)) {
                let message = model.owed.iter().find(
                    |o| matches!(o.item, Item::Entry(i) if model.delivery_ticket(i) == Some(&t.id)),
                );
                found.push(message.map_or_else(|| Item::Ticket(t.id.clone()), |o| o.item.clone()));
            }
            found.extend(
                model
                    .reports
                    .iter()
                    .filter(|r| r.id.starts_with(&lower))
                    .map(|r| Item::Report(r.id.clone())),
            );
        }
        match &found[..] {
            [item] => Ok(item.clone()),
            [] => Err(match (question, ask) {
                (Some(q), _) => format!("No question {q} on this board"),
                (_, Some(a)) if lower.len() >= 4 => {
                    format!("No ask {a} or ticket {id} on this board")
                }
                (_, Some(a)) => format!("No ask {a} on this board"),
                _ => format!("No {id} on this board; try Q6, A3 or a ticket ID"),
            }),
            [Item::Ask(a), ..] => Err(format!(
                "{id} is both ask {a} and a ticket ID; type {a} for the ask or more of the ticket ID"
            )),
            _ => Err(format!("{id} matches several items; type more of it")),
        }
    }

    /// Closes the input panel when its write succeeded, and says how it went either way. Only
    /// the panel that sent request `op` changes: one closed and opened again since is another
    /// draft, which an old answer must not close.
    fn sent(&mut self, op: u64, result: Result<()>, done: String) {
        let ours = match &mut self.input {
            Some(Input::Answer { pending, .. } | Input::Compose { pending, .. })
                if *pending == Some(op) =>
            {
                *pending = None;
                true
            }
            _ => false,
        };
        match result {
            Ok(()) => {
                if ours {
                    self.input = None;
                }
                self.say(done);
            }
            Err(error) => self.say(failed(&error, ours)),
        }
    }

    /// A title and the full text for an item's text screen, and the ticket and report whose
    /// text still has to be fetched into it.
    fn full_text(&self, item: &Item) -> (String, String, Option<(String, String)>) {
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
                (format!("{who} wrote"), text.clone(), None)
            }
            (
                _,
                Some(
                    Event::TicketQueued { ticket, .. }
                    | Event::TicketStarted { ticket, .. }
                    | Event::TicketFinished { ticket, .. },
                ),
            )
            | (Item::Ticket(ticket), _) => self.ticket_text(ticket, None),
            // A report entry shows that report, a mid-ticket one included.
            (_, Some(Event::ReportArrived { ticket, report, .. })) => {
                self.ticket_text(ticket, Some(report))
            }
            (
                _,
                Some(
                    Event::QuestionFiled { question }
                    | Event::QuestionAnswered { question, .. }
                    | Event::QuestionWithdrawn { question, .. },
                ),
            )
            | (Item::Question(question), _) => match model.question(*question) {
                Some(q) => (
                    format!("{} [{}]", q.id, q.ask),
                    widgets::question_text(q),
                    None,
                ),
                None => (question.to_string(), String::new(), None),
            },
            (Item::Report(id), _) => match model.report(id).and_then(|r| r.ticket.clone()) {
                Some(ticket) => self.ticket_text(&ticket, Some(id)),
                None => {
                    let text = model.report(id).map(|r| r.text.clone()).unwrap_or_default();
                    ("Report".into(), text, None)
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
                    None,
                )
            }
            (Item::Entry(index), _) => {
                let text = model
                    .entries
                    .get(*index)
                    .map(|row| widgets::entry_text(model, row))
                    .unwrap_or_default();
                ("Thread entry".into(), text, None)
            }
            (Item::Ask(id), _) => (id.to_string(), String::new(), None),
        }
    }

    /// A ticket's text, and report `chosen` or else the report that finished it, or its latest
    /// from while it ran: from the snapshot while the sous hasn't read it, else still to fetch
    /// from the kitchen's history.
    fn ticket_text(
        &self,
        id: &str,
        chosen: Option<&str>,
    ) -> (String, String, Option<(String, String)>) {
        let model = &self.model;
        let Some(t) = model.ticket(id) else {
            return (
                format!("Ticket {id}"),
                "This ticket is no longer in the kitchen.".into(),
                None,
            );
        };
        let title = format!("{} · {} · {}", t.cook, crate::state::short(&t.id), t.status);
        let report = chosen.or(model.latest_report(&t.id));
        let unread = match report {
            Some(id) => model.unread_report(id),
            None => model.report_for(&t.id),
        };
        let mut body = t.text.clone();
        let mut fetch = None;
        if let Some(report) = unread {
            body.push_str(&format!(
                "\n\nReport ({}):\n{}",
                report.outcome, report.text
            ));
        } else if let Some(text) = report.and_then(|r| self.fetched.get(r)) {
            body.push_str(&format!("\n\nReport ({}):\n{text}", t.status));
        } else if let Some(report) = report {
            body.push_str(&format!("\n\nReport ({}):\n{LOADING}", t.status));
            fetch = Some((t.id.clone(), report.to_owned()));
        }
        (title, body, fetch)
    }

    fn draw(&mut self, frame: &mut Frame) {
        let area = frame.area();
        let now = crate::pause::now();
        let width = usize::from(area.width);
        let panel = self.panel(width, usize::from(area.height / 2));
        // The rule, then the chosen option's row, lead the picker's lines; the row must be wide
        // enough for its marker, its number and the start of its label.
        let number = match &self.input {
            Some(Input::Answer { choice, .. }) => (choice + 1).to_string().len() + 1,
            _ => 0,
        };
        self.choice_shown = panel.len() >= 2 && width >= 2 + number + LABEL_SEEN;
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
            fetched: &self.fetched,
            fetch_error: self.fetch_error.as_ref(),
        };
        let hint_text = match self.screens.last_mut() {
            Some(Screen::Thread { ask, cursor }) => {
                let rows = super::history::rows(cx.model, *ask);
                let selected = cursor.resolve(&rows);
                super::history::draw(frame, body, &cx, *ask, selected);
                "↵ open · m msg · a answer · c cook · s sous · Esc back"
            }
            Some(Screen::Text {
                title,
                body: text,
                scroll,
                ..
            }) => {
                // Wrapped here, so scrolling counts the rows on screen and stops at the end.
                let width = usize::from(body.width);
                let mut lines = vec![
                    Line::from(Span::styled(widgets::truncate(title, width), BOLD)),
                    Line::default(),
                ];
                for line in text.lines() {
                    let indent = line.len() - line.trim_start().len();
                    for row in super::digest::wrap(line, width, indent, indent) {
                        lines.push(Line::raw(format!("{}{row}", " ".repeat(indent))));
                    }
                }
                let last = lines.len().saturating_sub(usize::from(body.height));
                *scroll = (*scroll).min(u16::try_from(last).unwrap_or(u16::MAX));
                frame.render_widget(Paragraph::new(lines).scroll((*scroll, 0)), body);
                "j/k scroll · Esc back"
            }
            None => {
                self.tree.draw(frame, body, &cx);
                self.tree.hint()
            }
        };
        let wanted = match self.screens.is_empty() {
            true => self
                .tree
                .detail()
                .and_then(|item| super::detail::report_to_fetch(&cx, &item)),
            false => None,
        };
        frame.render_widget(Paragraph::new(panel), panel_area);
        let hint_text = match (&self.input, self.screens.is_empty()) {
            (Some(Input::Answer { editing: true, .. }), _) => {
                "Type your answer · Enter send · Esc back to the options".to_owned()
            }
            (
                Some(Input::Answer {
                    choice, question, ..
                }),
                _,
            ) if self.model.question(*question).map(|q| q.options.len()) == Some(*choice) => {
                "j/k pick · Enter write an answer · Esc cancel".to_owned()
            }
            (Some(Input::Answer { .. }), _) => {
                "j/k pick · 1-9 option · Enter send · Esc cancel".to_owned()
            }
            (Some(Input::Compose { .. }), _) => "Enter send · Esc cancel".to_owned(),
            (Some(Input::Find { .. }), _) => "Enter go · Esc cancel".to_owned(),
            // The shell's own keys go last, and only while the tree's keys fit beside them.
            (None, true) => {
                let keys = SHELL_KEYS
                    .iter()
                    .find(|keys| hint_text.width() + keys.width() <= width);
                format!("{hint_text}{}", keys.unwrap_or(&""))
            }
            (None, false) => hint_text.to_owned(),
        };
        let hint_line = match &self.toast {
            Some(toast) => Span::styled(widgets::truncate(toast, width), YOU),
            None => Span::styled(widgets::truncate(&hint_text, width), DIM),
        };
        frame.render_widget(Paragraph::new(Line::from(hint_line)), hint);
        // A failed fetch waits until the pane has moved off its report.
        if self.fetch_error.as_ref().map(|(r, _)| r) != wanted.as_ref().map(|(_, r)| r) {
            self.fetch_error = None;
        }
        if let Some((ticket, report)) = wanted
            && self.fetching.is_none()
            && self.fetch_error.is_none()
            && self
                .worker
                .send(Job::Report {
                    ticket,
                    report: report.clone(),
                })
                .is_ok()
        {
            self.fetching = Some(report);
        }
    }

    fn header(&self, width: usize, now: u64) -> Line<'static> {
        let title = if self.kitchen.is_empty() {
            "kitchen board".to_owned()
        } else {
            format!("kitchen board · {}", self.kitchen)
        };
        // A stale marker always shows whole; the reason, then the title, give way to it.
        let (right, style) = match &self.stale {
            Some(stale) => {
                let since = match age(now, stale.since).as_str() {
                    "now" => "STALE just now".to_owned(),
                    ago => format!("STALE {ago}"),
                };
                let long = format!("{since} · reconnecting: {}", stale.why);
                let room = width.saturating_sub(title.width().min(20) + 1);
                let right = if long.width() <= room {
                    long
                } else if since.width() + 18 <= room {
                    widgets::truncate(&long, room)
                } else {
                    since
                };
                (right, STALE)
            }
            None => (String::new(), DIM),
        };
        let title = widgets::truncate(&title, width.saturating_sub(right.width() + 1));
        let gap = width.saturating_sub(title.width() + right.width());
        Line::from(vec![
            Span::styled(title, BOLD),
            Span::raw(" ".repeat(gap.max(1))),
            Span::styled(right, style),
        ])
    }

    /// The open input panel's lines, at most `height` of them, or none.
    fn panel(&self, width: usize, height: usize) -> Vec<Line<'static>> {
        let rule = |title: String| {
            let title = widgets::truncate(&format!("── {title} "), width);
            let fill = width.saturating_sub(title.chars().count());
            Line::from(Span::styled(format!("{title}{}", "─".repeat(fill)), DIM))
        };
        match &self.input {
            None => Vec::new(),
            Some(Input::Find { text }) => vec![
                rule("Go to an ask, question, ticket or report ID".into()),
                Line::from(vec![
                    Span::styled("› ", YOU),
                    Span::raw(tail(text, width.saturating_sub(3))),
                    Span::styled("▏", YOU),
                ]),
            ],
            Some(Input::Compose {
                ask, text, pending, ..
            }) => {
                let title = self
                    .model
                    .ask(*ask)
                    .map(|a| a.ask.title.clone())
                    .unwrap_or_default();
                vec![
                    rule(if pending.is_some() {
                        format!("Sending to the sous about {ask} {title}…")
                    } else {
                        format!("Message the sous about {ask} {title}")
                    }),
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
                editing,
                pending,
            }) => {
                let Some(q) = self.model.question(*question) else {
                    return Vec::new();
                };
                let title = if pending.is_some() {
                    format!("{} [{}] · sending…", q.id, q.ask)
                } else {
                    format!("{} [{}]", q.id, q.ask)
                };
                let mut lines = vec![rule(title)];
                let wrapped = super::digest::wrap(&q.text, width, 2, 2);
                // The chosen option comes first: the question gets up to three lines only
                // where the panel has room for them and for the option's two.
                let room = match height {
                    0..=3 => 0,
                    4..=5 => 1,
                    _ => (height - 5).min(3),
                };
                for line in wrapped.iter().take(room) {
                    lines.push(Line::from(Span::styled(format!("  {line}"), BOLD)));
                }
                let rows = answer_rows(q, *choice, words, *editing, width);
                let options = height.saturating_sub(lines.len());
                lines.extend(window(rows, *choice, options));
                lines
            }
        }
    }
}

/// The picker's rows, one per option (its label, then its reason) and then the "Write an
/// answer" row, each with the lines it takes.
fn answer_rows(
    q: &Question,
    choice: usize,
    words: &str,
    editing: bool,
    width: usize,
) -> Vec<Vec<Line<'static>>> {
    let mut rows: Vec<_> = q
        .options
        .iter()
        .enumerate()
        .map(|(n, option)| {
            let on = choice == n;
            let recommended = if n + 1 == q.recommend {
                " (recommended)"
            } else {
                ""
            };
            let label = vec![
                Span::styled(format!("{} ", n + 1), YOU),
                Span::styled(option.label.clone(), BOLD),
                Span::styled(recommended, YOU),
            ];
            let reason = Line::from(Span::styled(
                widgets::truncate(&format!("    {}", option.reason), width),
                DIM,
            ));
            vec![
                widgets::row(on, label, None, width),
                if on {
                    reason.style(widgets::SELECTED)
                } else {
                    reason
                },
            ]
        })
        .collect();
    let on = choice == q.options.len();
    let write = if editing {
        vec![
            Span::styled("Your answer: ", YOU),
            Span::raw(tail(words, width.saturating_sub(18))),
            Span::styled("▏", YOU),
        ]
    } else if words.is_empty() {
        vec![Span::styled("Write an answer…", YOU)]
    } else {
        vec![
            Span::styled("Write an answer: ", YOU),
            Span::raw(words.to_owned()),
        ]
    };
    rows.push(vec![widgets::row(on, write, None, width)]);
    rows
}

/// At most `height` lines of `rows`: row `keep` always comes first, its leading lines kept when
/// it alone is taller, then whole rows around it that fit, with a line saying how many more sit
/// above or below where there is room for one.
fn window(mut rows: Vec<Vec<Line<'static>>>, keep: usize, height: usize) -> Vec<Line<'static>> {
    let total: usize = rows.iter().map(Vec::len).sum();
    if total <= height {
        return rows.into_iter().flatten().collect();
    }
    if let Some(row) = rows.get_mut(keep) {
        row.truncate(height);
    }
    let mut used = rows.get(keep).map_or(0, Vec::len);
    // Neighbours leave a line each for the counts above and below.
    let room = height.saturating_sub(2).max(used);
    let (mut start, mut end) = (keep, keep + 1);
    while end < rows.len() && used + rows[end].len() <= room {
        used += rows[end].len();
        end += 1;
    }
    while start > 0 && used + rows[start - 1].len() <= room {
        start -= 1;
        used += rows[start].len();
    }
    let more = |n: usize, way: &str| Line::from(Span::styled(format!("  {way} {n} more"), DIM));
    let below = rows.len() - end;
    let mut lines = Vec::new();
    if start > 0 && used < height {
        lines.push(more(start, "↑"));
        used += 1;
    }
    lines.extend(rows.into_iter().skip(start).take(end - start).flatten());
    if below > 0 && used < height {
        lines.push(more(below, "↓"));
    }
    lines
}

/// The keys of a thread screen.
fn thread_key(model: &Model, ask: AskId, cursor: &mut Cursor, key: KeyEvent) -> Option<Action> {
    let rows = super::history::rows(model, ask);
    match key.code {
        KeyCode::Down | KeyCode::Char('j') => cursor.step(&rows, 1),
        KeyCode::Up | KeyCode::Char('k') => cursor.step(&rows, -1),
        KeyCode::Char('g') => cursor.select(&rows, 0),
        KeyCode::Char('G') => cursor.select(&rows, rows.len().saturating_sub(1)),
        KeyCode::Enter | KeyCode::Char('o') => {
            let item = cursor.selected(&rows)?;
            // An open question's entry answers it; a ticket shows its text and latest report,
            // and every other entry its full text.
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
        KeyCode::Char('c') => return cursor.selected(&rows).map(Action::Jump),
        KeyCode::Char('s') => return Some(Action::JumpToSous(Some(ask))),
        KeyCode::Char('e') => return Some(Action::OpenExplainer(ask)),
        KeyCode::Char('E') => return Some(Action::RefreshExplainer(ask)),
        _ => {}
    }
    None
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
    use crate::board::Author;
    use ratatui::{Terminal, backend::TestBackend};

    fn shell() -> Shell {
        let model = model(&state());
        Shell::new(
            Path::new("/nonexistent"),
            Caller::HeadChef,
            "test".into(),
            model,
            None,
        )
    }

    fn screen(shell: &mut Shell, width: u16) -> String {
        screen_of(shell, width, 30)
    }

    fn screen_of(shell: &mut Shell, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| shell.draw(frame)).unwrap();
        let buffer = terminal.backend().buffer();
        let text = (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        super::super::model::tests::mask_ids(&text)
    }

    fn press(shell: &mut Shell, code: KeyCode) -> bool {
        shell.handle(Msg::Key(KeyEvent::from(code)))
    }

    #[test]
    fn the_live_board_fits_sixty_columns_and_names_every_rows_id() {
        let text = screen(&mut shell(), 60);
        for want in [
            "kitchen board · test",
            "waiting on you · waiting on the sous",
            "▾ A1 Fix the login bug",
            "›   ? Q1 Ship today, or wait for review?",
            "#id qa Check the fix",
            "▾ A2 Add a test",
            "↵ open · o read · a ans · m msg · c/s jump · / find · q quit",
        ] {
            assert!(text.contains(want), "missing {want:?} in\n{text}");
        }
        assert!(!text.contains("Old idea"), "dropped asks are folded away");
    }

    #[test]
    fn a_wide_tree_shows_everything_about_the_selected_row_beside_it() {
        let mut state = state();
        let detail = "Review is a day out; the fix touches session.";
        state.board.questions[0].text = format!("Ship today, or wait for review?\n{detail}");
        let mut shell = shell();
        shell.handle(Msg::Feed(Feed::Snapshot(Box::new(model(&state)))));
        let wide = screen(&mut shell, 120);
        for want in [
            "│  Q1 Ship today, or wait for review?",
            "│  Review is a day out; the fix touches session.",
            "│  1. Ship today (recommended)",
            "│     users are locked out",
            "│  2. Wait",
            "│  ── Ask",
            "│  A1 Fix the login bug",
            "now You: Any news?",
            "J/K scroll detail",
        ] {
            assert!(wide.contains(want), "missing {want:?} in\n{wide}");
        }
        let row = selected_row(&mut shell, 120);
        let row = row.split('│').next().unwrap();
        assert!(!row.contains("Review is a day out"), "{row}");

        // The finished ticket: its whole text and the report that finished it.
        to_done(&mut shell);
        let wide = screen(&mut shell, 120);
        for want in [
            "│  eng · completed now",
            "│  Write a failing test",
            "│  for the login bug.",
            "│  Latest report (completed)",
            "│  DONE: test is red",
            "│  A2 Add a test",
        ] {
            assert!(wide.contains(want), "missing {want:?} in\n{wide}");
        }

        // Narrow: no pane, the card below, and Enter drills down into the ask's thread.
        let narrow = screen(&mut shell, 60);
        assert!(!narrow.contains('│'), "{narrow}");
        assert!(!narrow.contains("DONE: test is red"), "{narrow}");
        press(&mut shell, KeyCode::Enter);
        assert!(screen(&mut shell, 60).contains("A2 · Add a test · history"));
    }

    #[test]
    fn a_long_detail_scrolls_and_starts_over_for_the_next_row() {
        let mut state = state();
        let body: Vec<_> = (1..=60).map(|n| format!("line {n}")).collect();
        state.tickets[0].text = format!("Write a failing test\n{}", body.join("\n"));
        let mut shell = shell();
        shell.handle(Msg::Feed(Feed::Snapshot(Box::new(model(&state)))));
        to_done(&mut shell);
        let top = screen(&mut shell, 120);
        assert!(top.contains("│  line 1 ") && top.contains('↓'), "{top}");
        for _ in 0..30 {
            press(&mut shell, KeyCode::Char('J'));
        }
        let end = screen(&mut shell, 120);
        assert!(
            end.contains("│  line 60 ") && !end.contains("│  line 1 "),
            "{end}"
        );
        assert!(!end.contains('↓'), "the end is in view\n{end}");
        press(&mut shell, KeyCode::Char('k'));
        let next = screen(&mut shell, 120);
        assert!(
            next.contains("│  No reply yet to \"Then fix it\""),
            "{next}"
        );
        assert!(next.contains("│  You wrote"), "{next}");
    }

    #[test]
    fn a_detail_fetches_a_read_report_once_and_shows_it() {
        let mut state = state();
        state.reports.iter_mut().for_each(|r| r.acknowledged = true);
        let ticket = state.tickets[0].id.clone();
        let mut shell = shell();
        shell.handle(Msg::Feed(Feed::Snapshot(Box::new(model(&state)))));
        to_done(&mut shell);
        assert!(screen(&mut shell, 120).contains(LOADING));
        let report = shell.model.latest_report(&ticket).unwrap().to_owned();
        assert_eq!(shell.fetching.as_deref(), Some(report.as_str()));
        shell.finish(Done::Report {
            ticket: ticket.clone(),
            report: report.clone(),
            text: Ok("DONE: \u{1b}[31mred".into()),
        });
        assert!(shell.fetching.is_none());
        let text = screen(&mut shell, 120);
        assert!(text.contains("│  DONE: red"), "{text}");
        assert!(
            shell.fetching.is_none(),
            "a fetched report is not fetched again"
        );
        // The text screen uses it too, without fetching.
        shell.apply(Action::OpenText(Item::Ticket(ticket)));
        let Some(Screen::Text { body, waiting, .. }) = shell.screens.last() else {
            panic!("no text screen")
        };
        assert!(body.contains("DONE: red") && waiting.is_none(), "{body}");
    }

    #[test]
    fn a_failed_report_fetch_is_shown_not_kept_and_tried_again_on_reselect_or_reconnect() {
        let mut state = state();
        state.reports.iter_mut().for_each(|r| r.acknowledged = true);
        let ticket = state.tickets[0].id.clone();
        let mut shell = shell();
        shell.handle(Msg::Feed(Feed::Snapshot(Box::new(model(&state)))));
        to_done(&mut shell);
        screen(&mut shell, 120);
        let report = shell.model.latest_report(&ticket).unwrap().to_owned();
        let fail = |shell: &mut Shell| {
            shell.finish(Done::Report {
                ticket: ticket.clone(),
                report: report.clone(),
                text: Err("kitchen not open".into()),
            })
        };
        fail(&mut shell);
        let text = screen(&mut shell, 120);
        assert!(
            text.contains("│  Couldn't fetch the report: kitchen not open"),
            "{text}"
        );
        assert!(shell.fetched.is_empty(), "an error is not a report");
        assert!(shell.fetching.is_none(), "no retry while it stays selected");

        press(&mut shell, KeyCode::Char('k'));
        screen(&mut shell, 120);
        press(&mut shell, KeyCode::Char('j'));
        assert!(screen(&mut shell, 120).contains(LOADING));
        assert_eq!(shell.fetching.as_deref(), Some(report.as_str()));

        fail(&mut shell);
        screen(&mut shell, 120);
        assert!(shell.fetching.is_none());
        shell.handle(Msg::Feed(Feed::Lost("gone".into())));
        shell.handle(Msg::Feed(Feed::Snapshot(Box::new(model(&state)))));
        screen(&mut shell, 120);
        assert_eq!(shell.fetching.as_deref(), Some(report.as_str()));
    }

    #[test]
    fn a_narrow_board_reads_a_questions_whole_text_with_o() {
        let mut state = state();
        state.board.questions[0].text = "Ship today?\nReview is a day out.".into();
        let mut shell = shell();
        shell.handle(Msg::Feed(Feed::Snapshot(Box::new(model(&state)))));
        let text = screen(&mut shell, 60);
        assert!(
            text.contains("More to it: o read the full question"),
            "{text}"
        );
        assert!(text.contains("o read"), "{text}");
        assert!(!text.contains("Review is a day out."), "{text}");
        press(&mut shell, KeyCode::Char('o'));
        let text = screen(&mut shell, 60);
        assert!(text.contains("Review is a day out."), "{text}");
        assert!(text.contains("1. Ship today (recommended)"), "{text}");
    }

    /// Selects the finished ticket on a wide board, its detail beside the tree.
    fn to_done(shell: &mut Shell) {
        screen(shell, 120);
        let done = shell.model.done[0].clone();
        jump(shell, crate::state::short(&done));
    }

    fn jump(shell: &mut Shell, id: &str) {
        press(shell, KeyCode::Char('/'));
        for c in id.chars() {
            press(shell, KeyCode::Char(c));
        }
        press(shell, KeyCode::Enter);
    }

    #[test]
    fn slash_jumps_to_an_id_with_its_full_detail() {
        // Wide, the row is selected and its detail shows beside the tree.
        let mut shell = shell();
        press(&mut shell, KeyCode::Char('G'));
        screen(&mut shell, 120);
        let prompt = {
            press(&mut shell, KeyCode::Char('/'));
            let text = screen(&mut shell, 120);
            press(&mut shell, KeyCode::Esc);
            text
        };
        assert!(
            prompt.contains("Go to an ask, question, ticket or report ID"),
            "{prompt}"
        );
        jump(&mut shell, "q1");
        assert!(shell.screens.is_empty());
        let text = screen(&mut shell, 120);
        assert!(
            selected_row(&mut shell, 120).contains("? Q1 Ship today"),
            "{text}"
        );
        assert!(text.contains("│  1. Ship today (recommended)"), "{text}");

        // Narrow, it is selected and its full text opens over the board.
        let mut shell = super::tests::shell();
        press(&mut shell, KeyCode::Char('G'));
        screen(&mut shell, 60);
        jump(&mut shell, "Q1");
        assert!(screen(&mut shell, 60).contains("Q1 [A1]"));
        press(&mut shell, KeyCode::Esc);
        assert!(selected_row(&mut shell, 60).contains("? Q1 Ship today"));

        // An ask: its row, and narrow, its thread over the board.
        jump(&mut shell, "[A2]");
        assert!(matches!(
            shell.screens.last(),
            Some(Screen::Thread { ask, .. }) if *ask == AskId(2)
        ));
        press(&mut shell, KeyCode::Esc);
        assert!(selected_row(&mut shell, 60).contains("A2 Add a test"));

        // A finished ticket's folded row opens to select it.
        let mut state = state();
        state.reports.iter_mut().for_each(|r| r.acknowledged = true);
        let mut shell = super::tests::shell();
        shell.handle(Msg::Feed(Feed::Snapshot(Box::new(model(&state)))));
        assert!(screen(&mut shell, 60).contains("▸ done (1)"));
        let done = shell.model.done[0].clone();
        jump(&mut shell, crate::state::short(&done));
        press(&mut shell, KeyCode::Esc);
        let row = selected_row(&mut shell, 60);
        assert!(row.contains("#id eng Write a failing test"), "{row}");
    }

    #[test]
    fn owed_rows_show_their_own_id_and_slash_reaches_them() {
        let mut shell = shell();
        let report = shell.model.reports[0].id.clone();
        let (index, ticket) = shell
            .model
            .owed
            .iter()
            .find_map(|o| match o.item {
                Item::Entry(i) => Some((i, shell.model.delivery_ticket(i)?.to_owned())),
                _ => None,
            })
            .unwrap();
        let text = screen(&mut shell, 60);
        assert!(text.contains("#id No reply yet"), "{text}");
        assert!(text.contains("#id A head-chef message is queued"), "{text}");
        screen(&mut shell, 120);
        jump(&mut shell, crate::state::short(&ticket));
        assert!(shell.screens.is_empty(), "the message's row shows it all");
        screen(&mut shell, 120);
        assert_eq!(shell.tree.detail(), Some(Item::Entry(index)));
        // An unread report shows on its ticket's row, so it opens on its own screen.
        jump(&mut shell, &report);
        let text = screen(&mut shell, 120);
        assert!(text.contains("DONE: test is red"), "{text}");
        assert!(!shell.screens.is_empty());
    }

    #[test]
    fn a_hex_ticket_id_that_reads_as_an_ask_finds_the_ticket_or_says_both() {
        let mut state = state();
        state.tickets[1].id = format!("a1234567{}", &state.tickets[1].id[8..]);
        let mut shell = shell();
        shell.handle(Msg::Feed(Feed::Snapshot(Box::new(model(&state)))));
        screen(&mut shell, 120);
        jump(&mut shell, "a1234567");
        screen(&mut shell, 120);
        assert_eq!(
            shell.tree.detail(),
            Some(Item::Ticket(state.tickets[1].id.clone()))
        );
        shell.model.asks[0].ask.id = AskId(1234567);
        jump(&mut shell, "a1234567");
        let text = screen(&mut shell, 120);
        assert!(
            text.contains("#id is both ask A1234567 and a ticket ID"),
            "{text}"
        );
    }

    #[test]
    fn an_unknown_id_says_so_and_changes_nothing() {
        let mut shell = shell();
        let before = selected_row(&mut shell, 60);
        for (id, said) in [
            ("Q99", "No question Q99 on this board"),
            ("A9", "No ask A9 on this board"),
            ("zzzz", "No zzzz on this board; try Q6, A3 or a ticket ID"),
        ] {
            jump(&mut shell, id);
            let text = screen(&mut shell, 60);
            assert!(text.contains(said), "{text}");
            assert!(shell.screens.is_empty());
            assert_eq!(selected_row(&mut shell, 60), before);
        }
    }

    #[test]
    fn every_row_names_its_question_ticket_or_ask_by_id() {
        let text = screen(&mut shell(), 120);
        for want in [
            "A1 Fix the login bug",
            "? Q1 Ship today",
            "#id qa Check the fix",
        ] {
            assert!(text.contains(want), "missing {want:?} in\n{text}");
        }
    }

    #[test]
    fn every_list_row_shows_only_a_questions_and_tickets_first_line() {
        let mut state = state();
        state.board.questions[0].text = "Ship today?\nHIDDEN question detail".into();
        state.tickets[0].text = "Write a failing test\nHIDDEN ticket detail".into();
        let mut shell = shell();
        shell.handle(Msg::Feed(Feed::Snapshot(Box::new(model(&state)))));
        for width in [60, 99] {
            let text = screen(&mut shell, width);
            assert!(text.contains("Ship today?"), "{text}");
            assert!(!text.contains("HIDDEN"), "at {width}\n{text}");
        }
    }

    /// The selected row on the main screen.
    fn selected_row(shell: &mut Shell, width: u16) -> String {
        let text = screen(shell, width);
        let row = text.lines().find(|line| line.trim_start().starts_with('›'));
        row.unwrap_or_else(|| panic!("nothing selected in\n{text}"))
            .trim_end()
            .to_owned()
    }

    #[test]
    fn answer_and_message_explain_when_they_have_no_target() {
        let mut shell = shell();
        shell.model = Model::default();
        press(&mut shell, KeyCode::Char('a'));
        let text = screen(&mut shell, 60);
        assert!(text.contains("No open question here"), "{text}");
        press(&mut shell, KeyCode::Char('m'));
        let text = screen(&mut shell, 60);
        assert!(text.contains("Select an ask to message the sous"), "{text}");
    }

    #[test]
    fn enter_on_a_question_opens_the_picker() {
        let mut shell = shell();
        press(&mut shell, KeyCode::Enter);
        assert!(
            matches!(shell.input, Some(Input::Answer { question, .. }) if question == shell.model.waiting[0]),
            "no picker"
        );
        assert!(shell.screens.is_empty(), "a screen opened too");
    }

    #[test]
    fn enter_on_an_ask_opens_its_thread_and_its_detail_shows_beside_it() {
        let mut shell = shell();
        press(&mut shell, KeyCode::Char('k'));
        assert!(selected_row(&mut shell, 120).contains("A1 Fix the login bug"));
        let text = screen(&mut shell, 120);
        for want in [
            "│  A1 Fix the login bug",
            "Questions",
            "Latest in the thread",
            "You: Any news?",
        ] {
            assert!(text.contains(want), "missing {want:?} in\n{text}");
        }
        press(&mut shell, KeyCode::Enter);
        assert!(matches!(
            shell.screens.last(),
            Some(Screen::Thread { ask, .. }) if *ask == AskId(1)
        ));
    }

    #[test]
    fn the_hint_keeps_cook_sous_jump_and_quit_at_sixty_columns() {
        let text = screen(&mut shell(), 60);
        let hint = text.lines().last().unwrap().trim_end();
        assert_eq!(
            hint,
            "↵ open · o read · a ans · m msg · c/s jump · / find · q quit"
        );
    }

    #[test]
    fn e_and_e_open_and_refresh_the_selected_asks_explainer() {
        let mut shell = shell();
        press(&mut shell, KeyCode::Char('e'));
        assert_eq!(shell.toast.as_deref(), Some("A1 has no explainer yet"));
        press(&mut shell, KeyCode::Char('E'));
        assert_eq!(
            shell.toast.as_deref(),
            Some("A1 has no explainer to refresh")
        );
    }

    #[test]
    fn a_blocked_cook_reads_as_blocked_not_working() {
        let mut shell = shell();
        let id = shell.model.queued.remove(0);
        let ticket = shell.model.tickets.iter_mut().find(|t| t.id == id).unwrap();
        ticket.status = "delivered".into();
        ticket.started_at = Some(1);
        shell.model.working.push(id.clone());
        shell.model.agents.push(super::super::model::AgentRow {
            name: "qa".into(),
            active: Some(id),
            blocked: Some("needs approval".into()),
        });
        let text = screen(&mut shell, 120);
        // The tree's rows; the detail pane may name the ticket too.
        let rows: Vec<_> = text
            .lines()
            .map(|line| line.split('│').next().unwrap())
            .filter(|row| row.contains("qa Check the fix"))
            .collect();
        assert!(!rows.is_empty(), "{text}");
        for row in rows {
            assert!(row.trim_end().ends_with("blocked"), "{row}");
        }
    }

    #[test]
    fn a_ticket_that_did_not_complete_reads_as_a_problem() {
        let mut state = state();
        let failed = state.queue_ticket(crate::state::Ticket {
            cook: "eng".into(),
            text: "Run the migration".into(),
            ask: Some(AskId(2)),
            ..Default::default()
        });
        let ticket = state.tickets.iter_mut().find(|t| t.id == failed).unwrap();
        ticket.status = "failed".into();
        ticket.finished_at = Some(1);
        let paused = state.queue_ticket(crate::state::Ticket {
            cook: "eng".into(),
            text: "Tidy the docs".into(),
            ask: Some(AskId(2)),
            ..Default::default()
        });
        let ticket = state.tickets.iter_mut().find(|t| t.id == paused).unwrap();
        ticket.status = "paused".into();
        ticket.finished_at = Some(2);
        let mut shell = shell();
        shell.handle(Msg::Feed(Feed::Snapshot(Box::new(model(&state)))));
        // Finished tickets fold away; selecting one unfolds them.
        jump(&mut shell, crate::state::short(&failed));
        shell.screens.clear();
        let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
        terminal.draw(|frame| shell.draw(frame)).unwrap();
        let buffer = terminal.backend().buffer();
        // The last match is a ticket's state at the right edge, not a sentence about it.
        let colour_of = |word: &str| {
            (0..buffer.area.height).rev().find_map(|y| {
                let line: String = (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect();
                let x = line.rfind(word)?;
                let x = line[..x].chars().count();
                Some(buffer[(u16::try_from(x).unwrap(), y)].fg)
            })
        };
        assert_eq!(colour_of("failed"), widgets::PROBLEM.fg);
        assert_eq!(
            colour_of("paused"),
            widgets::DIM.fg,
            "a pause is no failure"
        );
    }

    #[test]
    fn a_lost_stream_marks_the_board_stale_until_a_fresh_snapshot() {
        let mut shell = shell();
        shell.handle(Msg::Feed(Feed::Lost("supervisor gone".into())));
        let text = screen(&mut shell, 60);
        assert!(text.contains("STALE just now · reconnecting:"), "{text}");
        assert!(text.contains("Ship today"), "the last snapshot stays up");
        // A long kitchen name gives way: the marker always shows whole.
        shell.kitchen = "a-kitchen-with-a-very-long-name-indeed-and-then-some".into();
        let text = screen(&mut shell, 40);
        assert!(
            text.lines().next().unwrap().ends_with("STALE just now"),
            "{text}"
        );
        shell.handle(Msg::Feed(Feed::Snapshot(Box::new(model(&state())))));
        assert!(!screen(&mut shell, 60).contains("STALE"));
    }

    #[test]
    fn the_kitchen_name_reasons_and_messages_reach_the_screen_as_plain_text() {
        let mut shell = Shell::new(
            Path::new("/nonexistent"),
            Caller::HeadChef,
            "pr\u{1b}]0;owned\u{7}oj\u{9b}2J".into(),
            model(&state()),
            None,
        );
        shell.handle(Msg::Feed(Feed::Lost("gone\u{1b}[31m\nfor now".into())));
        let text = screen(&mut shell, 100);
        assert!(text.contains("kitchen board · proj "), "{text}");
        assert!(text.contains("reconnecting: gone for now"), "{text}");
        shell.say("Not sent: \u{9d}8;;x\u{9c}refused");
        assert!(screen(&mut shell, 100).contains("Not sent: refused"));
    }

    #[test]
    fn a_board_from_a_recreated_kitchen_drops_every_screen_and_selection() {
        let mut shell = shell();
        shell.apply(Action::OpenThread(AskId(2)));
        shell.apply(Action::Compose {
            ask: AskId(2),
            text: "half".into(),
        });
        press(&mut shell, KeyCode::Esc);
        shell.apply(Action::Compose {
            ask: AskId(2),
            text: "half".into(),
        });
        // The same kitchen sends a new revision: everything stays.
        shell.handle(Msg::Feed(Feed::Snapshot(Box::new(model(&state())))));
        assert!(shell.input.is_some() && !shell.screens.is_empty());
        // A recreated kitchen has a new history: A2 is some other ask now.
        let mut again = state();
        again.board.history = "another".into();
        shell.handle(Msg::Feed(Feed::Snapshot(Box::new(model(&again)))));
        assert!(shell.input.is_none() && shell.screens.is_empty());
        assert!(screen(&mut shell, 60).contains("the board starts over"));
    }

    #[test]
    fn a_long_text_scrolls_to_its_last_wrapped_row_and_no_further() {
        let mut state = state();
        let words: Vec<_> = (1..=400).map(|n| format!("word{n}")).collect();
        state.tickets[1].text = format!("{}\n  indented END", words.join(" "));
        let mut shell = shell();
        shell.handle(Msg::Feed(Feed::Snapshot(Box::new(model(&state)))));
        let ticket = shell.model.tickets[1].id.clone();
        shell.apply(Action::OpenText(Item::Ticket(ticket)));
        for _ in 0..200 {
            press(&mut shell, KeyCode::Char('j'));
            screen_of(&mut shell, 60, 20);
        }
        let text = screen_of(&mut shell, 60, 20);
        assert!(text.contains("  indented END"), "{text}");
        let rows: Vec<_> = text.lines().collect();
        // The last row sits just above the hint line, not scrolled off the top.
        assert!(rows[rows.len() - 2].contains("END"), "{text}");
    }

    #[test]
    fn an_asks_explainer_shows_its_age_and_its_keys_need_one() {
        let mut state = state();
        let now = crate::pause::now();
        state.board.asks[1].explainer = Some(crate::board::Explainer {
            link: "/tmp/a2.html".into(),
            set_at: now - 3 * 3600,
        });
        let mut shell = shell();
        shell.handle(Msg::Feed(Feed::Snapshot(Box::new(model(&state)))));
        let cx = Context {
            model: &shell.model,
            now,
            fetched: &shell.fetched,
            fetch_error: None,
        };
        let card: Vec<String> = widgets::card(&cx, &Item::Ask(AskId(2)))
            .iter()
            .map(|line| line.to_string())
            .collect();
        assert!(
            card[1].contains("Explainer attached 3h ago: e open · E ask for refresh"),
            "{card:?}"
        );
        assert!(!card.concat().contains("ticket"), "no counts: {card:?}");
        shell.apply(Action::OpenThread(AskId(2)));
        assert!(screen(&mut shell, 60).contains("open · Explainer attached 3h ago"));
        // An ask without one says so instead of asking anybody.
        shell.apply(Action::RefreshExplainer(AskId(1)));
        assert_eq!(
            shell.toast.as_deref(),
            Some("A1 has no explainer to refresh")
        );
        shell.apply(Action::OpenExplainer(AskId(1)));
        assert_eq!(shell.toast.as_deref(), Some("A1 has no explainer yet"));
    }

    #[test]
    fn a_fetched_report_or_its_error_reaches_the_text_screen_plain() {
        let mut state = state();
        let ticket = state.tickets[0].id.clone();
        // Read already, so the screen fetches it from the kitchen's history.
        state.reports.iter_mut().for_each(|r| r.acknowledged = true);
        let mut shell = shell();
        shell.handle(Msg::Feed(Feed::Snapshot(Box::new(model(&state)))));
        shell.apply(Action::OpenText(Item::Ticket(ticket.clone())));
        assert!(screen(&mut shell, 60).contains(LOADING));
        let report = shell.model.latest_report(&ticket).unwrap().to_owned();
        shell.finish(Done::Report {
            ticket,
            report,
            text: Err("kitchen not open: \u{1b}[2J\u{1b}]0;owned\u{7}\u{9b}31mgone".into()),
        });
        let text = screen(&mut shell, 60);
        assert!(text.contains("kitchen not open: gone"), "{text}");
        let Some(Screen::Text { body, .. }) = shell.screens.last() else {
            panic!("the text screen closed")
        };
        assert!(!body.contains(['\u{1b}', '\u{9b}', '\u{7}']), "{body:?}");
    }

    #[test]
    fn a_late_answer_changes_only_the_panel_that_sent_it() {
        // A kitchen that never answers, so nothing comes back on its own.
        let home = tempfile::tempdir().unwrap();
        let socket = crate::runtime::socket_path(home.path(), "control.sock").unwrap();
        let _ = std::fs::remove_file(&socket);
        let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let mut shell = Shell::new(
            home.path(),
            Caller::HeadChef,
            "test".into(),
            model(&state()),
            None,
        );
        let compose = |text: &str| Action::Compose {
            ask: AskId(1),
            text: text.into(),
        };
        shell.apply(compose("first"));
        press(&mut shell, KeyCode::Enter);
        let Some(Input::Compose {
            pending: Some(first),
            ..
        }) = shell.input
        else {
            panic!("the first message is not on its way")
        };
        // Given up on, and a new draft started on the same ask.
        press(&mut shell, KeyCode::Esc);
        shell.apply(compose("second"));
        shell.finish(Done::Messaged(first, AskId(1), Ok(())));
        assert!(
            matches!(&shell.input, Some(Input::Compose { text, pending: None, .. }) if text == "second"),
            "the old message's answer closed the new draft"
        );
        assert!(
            shell
                .toast
                .as_deref()
                .unwrap()
                .starts_with("Message saved and queued")
        );
        shell.finish(Done::Messaged(
            first,
            AskId(1),
            Err(anyhow::anyhow!("lost")),
        ));
        assert!(matches!(&shell.input, Some(Input::Compose { text, .. }) if text == "second"));
        // The draft's own answer still closes it.
        press(&mut shell, KeyCode::Enter);
        let Some(Input::Compose {
            pending: Some(second),
            ..
        }) = shell.input
        else {
            panic!("the second message is not on its way")
        };
        assert_ne!(first, second);
        shell.finish(Done::Messaged(second, AskId(1), Ok(())));
        assert!(shell.input.is_none());
        let _ = std::fs::remove_file(&socket);
    }

    #[test]
    fn a_signal_ends_an_open_viewer_and_the_wait_for_it() {
        let child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let ended = std::cell::Cell::new(false);
        let start = Instant::now();
        let polls = std::cell::Cell::new(0);
        let stop = || {
            polls.set(polls.get() + 1);
            polls.get() > 2
        };
        let status = wait_for_viewer(child, stop, || ended.set(true)).unwrap();
        assert!(ended.get(), "the viewer was closed");
        assert!(!status.success());
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "{:?}",
            start.elapsed()
        );
        // Without a signal, the wait is for the viewer to exit on its own.
        let child = std::process::Command::new("true").spawn().unwrap();
        let status = wait_for_viewer(child, || false, || panic!("nothing to close")).unwrap();
        assert!(status.success());
    }

    #[test]
    fn a_send_says_queued_not_sent_and_tells_a_refusal_from_a_lost_answer() {
        let mut shell = shell();
        shell.finish(Done::Messaged(1, AskId(1), Ok(())));
        let toast = shell.toast.clone().unwrap();
        assert!(
            toast.contains("queued") && !toast.contains("sent"),
            "{toast}"
        );
        shell.finish(Done::Answered(2, QuestionId(1), Ok(())));
        let toast = shell.toast.clone().unwrap();
        assert!(
            toast.contains("queued") && !toast.contains("sent"),
            "{toast}"
        );
        let refusal = crate::protocol::Refusal("Refused: ask A1 is done".into(), 3);
        shell.finish(Done::Refreshed(AskId(1), Err(refusal.into())));
        assert_eq!(shell.toast.as_deref(), Some("Not sent: ask A1 is done"));
        shell.finish(Done::Refreshed(AskId(1), Err(anyhow::anyhow!("timed out"))));
        assert_eq!(
            shell.toast.as_deref(),
            Some("Could not confirm the send. Check the ask's thread. Cause: timed out")
        );
        // What to do stays in view at 60 columns, however long the cause.
        let long = "the supervisor's answer did not arrive within the time allowed for it";
        shell.finish(Done::Refreshed(AskId(1), Err(anyhow::anyhow!(long))));
        let text = screen(&mut shell, 60);
        assert!(text.contains("Check the ask's thread."), "{text}");
    }

    #[test]
    fn an_answer_the_kitchen_refused_says_why_first_and_offers_no_retry() {
        let mut shell = shell();
        press(&mut shell, KeyCode::Enter);
        // The picker sends only an option it has shown.
        screen(&mut shell, 60);
        press(&mut shell, KeyCode::Enter);
        let Some(Input::Answer {
            pending: Some(op), ..
        }) = shell.input
        else {
            panic!("the answer is not on its way")
        };
        // Answered meanwhile from another session: the kitchen refuses this one.
        let refusal = crate::protocol::Refusal(
            "Refused: question Q1 was already answered with option 1. File a new question if the decision changed.".into(),
            3,
        );
        shell.finish(Done::Answered(op, QuestionId(1), Err(refusal.into())));
        let text = screen(&mut shell, 60);
        let hint = text.lines().last().unwrap();
        assert!(
            hint.starts_with("Not sent: question Q1 was already answered"),
            "{hint}"
        );
        assert!(!shell.toast.as_deref().unwrap().contains("tries again"));
    }

    #[test]
    fn a_question_opens_the_picker_on_the_recommended_option() {
        let mut shell = shell();
        press(&mut shell, KeyCode::Enter);
        let text = screen(&mut shell, 60);
        assert!(text.contains("── Q1 [A1]"), "{text}");
        assert!(text.contains("› 1 Ship today (recommended)"), "{text}");
        assert!(
            text.contains("1-9 option · Enter send · Esc cancel"),
            "{text}"
        );
        // Letters choose nothing; the "Write an answer" row is where words go.
        press(&mut shell, KeyCode::Char('x'));
        press(&mut shell, KeyCode::Char('j'));
        press(&mut shell, KeyCode::Char('j'));
        let text = screen(&mut shell, 60);
        assert!(text.contains("› Write an answer…"), "{text}");
        assert!(text.contains("Enter write an answer"), "{text}");
        press(&mut shell, KeyCode::Enter);
        for c in "ok jk 12".chars() {
            press(&mut shell, KeyCode::Char(c));
        }
        let text = screen(&mut shell, 60);
        assert!(text.contains("› Your answer: ok jk 12"), "{text}");
        assert!(
            text.contains("Type your answer · Enter send · Esc back"),
            "{text}"
        );
        // Esc leaves the words for the options, then closes the picker.
        press(&mut shell, KeyCode::Esc);
        assert!(screen(&mut shell, 60).contains("› Write an answer: ok jk 12"));
        press(&mut shell, KeyCode::Esc);
        assert!(shell.input.is_none());
        assert!(
            !press(&mut shell, KeyCode::Char('q')),
            "q quits the main screen"
        );
    }

    #[test]
    fn a_long_picker_keeps_the_chosen_option_and_its_reason_in_view() {
        let mut state = state();
        let options = (1..=7)
            .map(|n| crate::board::Choice {
                label: format!("Option {n}"),
                reason: format!("reason {n}"),
            })
            .collect();
        let q = state
            .file_question(AskId(2), "Which one?", options, 7)
            .unwrap();
        let mut shell = shell();
        shell.handle(Msg::Feed(Feed::Snapshot(Box::new(model(&state)))));
        shell.apply(Action::Answer(q));
        let text = screen_of(&mut shell, 60, 24);
        assert!(text.contains("› 7 Option 7 (recommended)"), "{text}");
        assert!(text.contains("    reason 7"), "{text}");
        assert!(text.contains("↑ ") && text.contains(" more"), "{text}");
        press(&mut shell, KeyCode::Char('1'));
        let text = screen_of(&mut shell, 60, 24);
        assert!(
            text.contains("› 1 Option 1") && text.contains("↓ "),
            "{text}"
        );
    }

    #[test]
    fn a_short_terminal_shows_the_chosen_option_or_sends_nothing() {
        let mut state = state();
        let options = (1..=7)
            .map(|n| crate::board::Choice {
                label: format!("Option {n}"),
                reason: format!("reason {n}"),
            })
            .collect();
        let q = state
            .file_question(AskId(2), "Which one?", options, 7)
            .unwrap();
        let mut shell = shell();
        shell.handle(Msg::Feed(Feed::Snapshot(Box::new(model(&state)))));
        shell.apply(Action::Answer(q));
        for height in [12, 9, 7, 6, 5, 4] {
            let text = screen_of(&mut shell, 60, height);
            assert!(
                text.contains("› 7 Option 7 (recommended)"),
                "{height} rows:\n{text}"
            );
            if height >= 6 {
                assert!(text.contains("    reason 7"), "{height} rows:\n{text}");
            }
        }
        // Too short to show any option: Enter sends nothing and says why.
        let text = screen_of(&mut shell, 60, 3);
        assert!(!text.contains("Option 7"), "{text}");
        press(&mut shell, KeyCode::Enter);
        assert!(matches!(
            shell.input,
            Some(Input::Answer { pending: None, .. })
        ));
        assert!(
            shell
                .toast
                .as_deref()
                .unwrap()
                .starts_with("Make the terminal larger")
        );
        // Back at a size that shows it, Enter sends it.
        screen_of(&mut shell, 60, 12);
        press(&mut shell, KeyCode::Enter);
        assert!(matches!(
            shell.input,
            Some(Input::Answer {
                pending: Some(_),
                ..
            })
        ));
    }

    #[test]
    fn a_closed_viewer_is_ended_even_behind_a_full_request_queue() {
        // A kitchen that answers only end-view requests, and records every request.
        let home = tempfile::tempdir().unwrap();
        let socket = crate::runtime::socket_path(home.path(), "control.sock").unwrap();
        let _ = std::fs::remove_file(&socket);
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let record = seen.clone();
        std::thread::spawn(move || {
            use std::io::{BufRead, Write};
            let mut open = Vec::new();
            for mut stream in listener.incoming().flatten() {
                let mut line = String::new();
                std::io::BufReader::new(&stream)
                    .read_line(&mut line)
                    .unwrap();
                if line.contains("end-view") {
                    let answer = crate::protocol::stamp(&serde_json::json!({"ended": 1})).unwrap();
                    writeln!(stream, "{answer}").unwrap();
                }
                record.lock().unwrap().push(line);
                open.push(stream);
            }
        });
        let mut shell = Shell::new(
            home.path(),
            Caller::HeadChef,
            "test".into(),
            model(&state()),
            None,
        );
        // Jumps the kitchen never answers fill the worker and its queue.
        let ticket = shell.model.tickets[0].id.clone();
        for _ in 0..8 {
            shell.apply(Action::Jump(Item::Ticket(ticket.clone())));
        }
        assert!(shell.toast.as_deref().unwrap().contains("still answering"));
        // A viewer whose setup failed partway, so its command exited with an error.
        let failed = std::process::Command::new("false").status();
        shell.viewer_closed("board-0a1b2c3d4e5f".into(), failed, None, None);
        assert!(
            shell
                .toast
                .as_deref()
                .unwrap()
                .starts_with("The agent's screen closed with an error")
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while !seen
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.contains("end-view") && l.contains("board-0a1b2c3d4e5f"))
        {
            assert!(Instant::now() < deadline, "the viewer was never ended");
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = std::fs::remove_file(&socket);
    }

    #[test]
    fn a_narrow_terminal_sends_only_an_option_it_shows_the_number_and_label_of() {
        let mut shell = shell();
        shell.apply(Action::Answer(QuestionId(1)));
        for width in [1, 2, 4, 6] {
            screen_of(&mut shell, width, 30);
            press(&mut shell, KeyCode::Enter);
            assert!(
                matches!(shell.input, Some(Input::Answer { pending: None, .. })),
                "{width} columns sent it"
            );
            assert!(
                shell
                    .toast
                    .as_deref()
                    .unwrap()
                    .starts_with("Make the terminal larger")
            );
        }
        // Marker, number and the first letters of the label: enough to send.
        let text = screen_of(&mut shell, 7, 30);
        assert!(text.contains("› 1 Sh"), "{text}");
        press(&mut shell, KeyCode::Enter);
        assert!(matches!(
            shell.input,
            Some(Input::Answer {
                pending: Some(_),
                ..
            })
        ));
    }

    /// The worker's results, once at least one has come back.
    fn wait_done(shell: &Shell) -> Vec<Done> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let done = shell.worker.done();
            if !done.is_empty() {
                return done;
            }
            assert!(Instant::now() < deadline, "the worker never answered");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn compose_id(shell: &Shell) -> (String, bool) {
        match &shell.input {
            Some(Input::Compose {
                request_id,
                pending,
                ..
            }) => (request_id.clone(), pending.is_some()),
            _ => panic!("the compose line closed"),
        }
    }

    #[test]
    fn a_supervisor_that_never_answers_never_holds_up_a_key() {
        // A kitchen whose socket takes connections and says nothing.
        let home = tempfile::tempdir().unwrap();
        let socket = crate::runtime::socket_path(home.path(), "control.sock").unwrap();
        let _ = std::fs::remove_file(&socket);
        let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let mut shell = Shell::new(
            home.path(),
            Caller::HeadChef,
            "test".into(),
            model(&state()),
            None,
        );
        shell.apply(Action::Compose {
            ask: AskId(1),
            text: "hello".into(),
        });
        let start = Instant::now();
        press(&mut shell, KeyCode::Enter);
        press(&mut shell, KeyCode::Enter);
        screen(&mut shell, 60);
        assert!(
            start.elapsed() < Duration::from_millis(200),
            "{:?}",
            start.elapsed()
        );
        assert!(compose_id(&shell).1, "the message is on its way");
        let _ = std::fs::remove_file(&socket);
    }

    #[test]
    fn a_message_that_fails_keeps_its_panel_and_retries_under_the_same_id() {
        let mut shell = shell();
        shell.apply(Action::Compose {
            ask: AskId(1),
            text: "hello".into(),
        });
        let (id, _) = compose_id(&shell);
        press(&mut shell, KeyCode::Enter);
        for done in wait_done(&shell) {
            shell.finish(done);
        }
        assert_eq!(compose_id(&shell), (id.clone(), false));
        let toast = shell.toast.as_deref().unwrap();
        assert!(
            toast.starts_with("Could not confirm the send. Press Enter to retry. Cause: "),
            "{toast}"
        );
        press(&mut shell, KeyCode::Enter);
        assert_eq!(
            compose_id(&shell),
            (id, true),
            "a retry reuses the request ID"
        );
    }

    #[test]
    fn an_attached_explainer_shows_in_history_without_its_link() {
        let mut state = state();
        state.board.note(
            Some(AskId(1)),
            Event::ExplainerSet {
                link: Some("/somewhere/private/page.html".into()),
            },
        );
        let mut shell = shell();
        shell.handle(Msg::Feed(Feed::Snapshot(Box::new(model(&state)))));
        shell.apply(Action::OpenThread(AskId(1)));
        let text = screen(&mut shell, 100);
        assert!(text.contains("Explainer attached"), "{text}");
        assert!(!text.contains("/somewhere"), "{text}");
    }

    #[test]
    fn a_message_from_just_now_says_so() {
        let mut state = state();
        state.post(AskId(1), Author::Sous, "On it").unwrap();
        let shell = {
            let mut shell = shell();
            shell.handle(Msg::Feed(Feed::Snapshot(Box::new(model(&state)))));
            shell
        };
        let index = shell.model.entries.len() - 1;
        let cx = Context {
            model: &shell.model,
            now: crate::pause::now(),
            fetched: &shell.fetched,
            fetch_error: None,
        };
        let text: Vec<String> = super::super::detail::lines(&cx, &Item::Entry(index), 80)
            .iter()
            .map(|l| l.to_string())
            .collect();
        assert!(
            text.iter().any(|l| l == "The sous wrote just now"),
            "{text:?}"
        );
    }

    #[test]
    fn an_earlier_report_is_labelled_as_one_with_its_own_outcome() {
        let mut state = state();
        let ticket = state.queue_ticket(crate::state::Ticket {
            cook: "eng".into(),
            text: "Migrate the store".into(),
            ask: Some(AskId(2)),
            ..Default::default()
        });
        let mid = "mid1".to_string();
        state.reports.push(crate::state::Report {
            id: mid.clone(),
            cook: "eng".into(),
            execution: None,
            ticket: Some(ticket.clone()),
            prompt: None,
            context: None,
            text: "BLOCKED: needs the key".into(),
            outcome: "blocked".into(),
            acknowledged: true,
            sent_to: None,
            screen: None,
            board_received_at: None,
            interim: true,
            received_at: None,
        });
        state.board.note(
            Some(AskId(2)),
            Event::ReportArrived {
                ticket: ticket.clone(),
                cook: "eng".into(),
                report: mid.clone(),
                interim: true,
            },
        );
        let fetched = BTreeMap::from([(mid.clone(), "BLOCKED: needs the key".to_string())]);
        let detail = |state: &crate::state::State, item: &Item| {
            let model = model(state);
            let cx = Context {
                model: &model,
                now: crate::pause::now(),
                fetched: &fetched,
                fetch_error: None,
            };
            super::super::detail::lines(&cx, item, 80)
                .iter()
                .map(|l| l.to_string())
                .collect::<Vec<_>>()
                .join("\n")
        };
        // Read while the ticket runs, a report from mid-ticket has no outcome of the ticket's.
        let text = detail(&state, &Item::Ticket(ticket.clone()));
        assert!(text.contains("Latest report\n"), "{text}");
        assert!(!text.contains("queued)"), "{text}");
        state.reports.last_mut().unwrap().acknowledged = false;
        state.report(&ticket, "DONE: migrated".into(), "completed");
        let text = detail(&state, &Item::Report(mid.clone()));
        assert!(text.contains("Earlier report (blocked)"), "{text}");
        let text = detail(&state, &Item::Ticket(ticket));
        assert!(text.contains("Latest report (completed)"), "{text}");
    }

    #[test]
    fn a_thread_names_answers_sent_and_mid_ticket_reports_and_opens_each_report() {
        let mut state = state();
        let ticket = state.queue_ticket(crate::state::Ticket {
            cook: "eng".into(),
            text: "Migrate the store".into(),
            ask: Some(AskId(2)),
            ..Default::default()
        });
        state.reports.push(crate::state::Report {
            id: "mid1".into(),
            cook: "eng".into(),
            execution: None,
            ticket: Some(ticket.clone()),
            prompt: None,
            context: None,
            text: "BLOCKED: needs the store's key".into(),
            outcome: "blocked".into(),
            acknowledged: false,
            sent_to: None,
            screen: None,
            board_received_at: None,
            interim: true,
            received_at: None,
        });
        state.board.note(
            Some(AskId(2)),
            Event::ReportArrived {
                ticket: ticket.clone(),
                cook: "eng".into(),
                report: "mid1".into(),
                interim: true,
            },
        );
        state.report(&ticket, "DONE: migrated".into(), "completed");
        state.board.note(
            Some(AskId(2)),
            Event::AnswerSent {
                ticket: "abc123".into(),
                kitchen: "billing".into(),
                answer_to: "def456".into(),
            },
        );
        let mut shell = shell();
        shell.handle(Msg::Feed(Feed::Snapshot(Box::new(model(&state)))));
        shell.apply(Action::OpenThread(AskId(2)));
        let text = screen(&mut shell, 60);
        // The ticket's queued, started, reported and finished events are its one line.
        let lines: Vec<_> = text
            .lines()
            .filter(|l| l.contains("Migrate the store"))
            .collect();
        assert_eq!(lines.len(), 1, "{text}");
        assert!(
            lines[0].contains("#id eng Migrate the store — completed"),
            "{text}"
        );
        assert!(!text.contains("reported"), "{text}");
        assert!(text.contains("Answer sent to billing"), "{text}");
        let entry = |interim: bool| {
            let index = shell.model.entries.iter().position(|row| {
                matches!(&row.entry.event, Event::ReportArrived { ticket: t, interim: i, .. }
                    if *t == ticket && *i == interim)
            });
            Item::Entry(index.unwrap())
        };
        let (_, mid, _) = shell.full_text(&entry(true));
        assert!(mid.contains("BLOCKED: needs the store's key"), "{mid}");
        let (_, last, _) = shell.full_text(&entry(false));
        assert!(last.contains("DONE: migrated"), "{last}");
        let (_, whole, _) = shell.full_text(&Item::Ticket(ticket.clone()));
        assert!(
            whole.contains("DONE: migrated"),
            "the finishing report: {whole}"
        );
    }

    #[test]
    fn a_history_wraps_every_entry_whole_keeps_its_header_and_opens_tickets() {
        let mut state = state();
        let long = format!("Please check {}the end.", "each part of it ".repeat(12));
        for n in 0..30 {
            state
                .post(AskId(2), Author::Sous, &format!("Note {n}"))
                .unwrap();
        }
        state.post(AskId(2), Author::Sous, &long).unwrap();
        let mut shell = shell();
        shell.handle(Msg::Feed(Feed::Snapshot(Box::new(model(&state)))));
        shell.apply(Action::OpenThread(AskId(2)));
        let text = screen(&mut shell, 60);
        let lines: Vec<_> = text.lines().collect();
        // Opened at the end, under a header that stays put.
        assert_eq!(lines[1].trim_end(), "A2 · Add a test · history", "{text}");
        assert!(text.contains("the end."), "the newest entry, whole: {text}");
        assert!(!text.contains('…'), "nothing is cut at the edge: {text}");
        assert!(!text.contains("Note 0"), "{text}");
        // Back to the top, the ticket's line opens its text and latest report.
        press(&mut shell, KeyCode::Char('g'));
        press(&mut shell, KeyCode::Char('j'));
        assert!(screen(&mut shell, 60).contains("› "), "{text}");
        press(&mut shell, KeyCode::Char('o'));
        let text = screen(&mut shell, 60);
        assert!(text.contains("Write a failing test"), "{text}");
        assert!(text.contains("DONE: test is red"), "{text}");
    }

    #[test]
    fn a_history_ticket_is_one_row_with_its_state_in_view() {
        let mut state = state();
        let title = "Write a failing test for the login bug that keeps going well past the edge";
        state.tickets[0].text = format!("{title}\nand its detail.");
        let mut shell = shell();
        shell.handle(Msg::Feed(Feed::Snapshot(Box::new(model(&state)))));
        shell.apply(Action::OpenThread(AskId(2)));
        let text = screen(&mut shell, 60);
        let lines: Vec<_> = text.lines().filter(|l| l.contains("#id eng")).collect();
        assert_eq!(lines.len(), 1, "{text}");
        assert!(
            lines[0].contains("…") && lines[0].trim_end().ends_with("— completed now"),
            "{text}"
        );
        assert!(!text.contains("past the edge"), "{text}");
        // The header's second line is the ask's state alone.
        assert_eq!(text.lines().nth(2).unwrap().trim_end(), "open", "{text}");
        press(&mut shell, KeyCode::Char('g'));
        press(&mut shell, KeyCode::Char('j'));
        press(&mut shell, KeyCode::Enter);
        let text = screen(&mut shell, 60);
        assert!(
            text.contains("past the edge") && text.contains("and its detail."),
            "{text}"
        );
    }

    #[test]
    fn a_thread_drills_down_to_full_text_and_back() {
        let mut shell = shell();
        shell.apply(Action::OpenThread(AskId(2)));
        let text = screen(&mut shell, 60);
        assert!(text.contains("A2 · Add a test · history"), "{text}");
        assert!(
            text.contains("#id eng Write a failing test — completed"),
            "{text}"
        );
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
        assert!(screen(&mut shell, 60).contains("▾ A1 Fix the login bug"));
    }
}
