//! `kitchen board`: the head chef's live view of one kitchen, and its plain-text digest and JSON
//! form for the sous. It is a client of the supervisor like any other command: it reads board
//! snapshots from the subscribe stream and writes only through the head chef's two requests
//! (answer a question, message the sous about an ask). It never changes asks or questions.
//!
//! The pieces:
//! - `model`: one snapshot read into owned records with all text made plain, plus everything the
//!   board derives from it (waiting on you, owed by the sous, cooks, done). Rebuilt whole from
//!   every snapshot. Nothing else derives board state.
//! - `digest`: the digest and JSON form, built from the model in one shared order.
//! - `client`: the stream connection (reconnecting, with a stale marker meanwhile) and the writes.
//! - `worker`: the thread that makes the board's requests, so the screen never waits on them.
//! - `shell`: the terminal, the event loop, and everything every layout shares: the header and
//!   hint line, the thread view, the full-text view, the answer picker and the compose line.
//! - `detail`: everything about one item, unabridged, for a pane beside a list.
//! - `widgets`: styles and drawing helpers a layout may reuse, including the thread itself.
//! - `jump`: showing an agent's own screen from the board, and coming back.
//! - `keys`: the thread that reads the terminal, so a closed one can never hold up the board.
//! - `layouts`: one module per layout (Lanes, Tree, Threads).
//!
//! # Writing a layout
//!
//! A layout owns the main screen and nothing else. It implements [`Layout`]: `draw` renders the
//! model into the area between the shell's header and hint line, and `key` turns a key press on
//! the main screen into an [`Action`] for the shell to carry out. A layout never talks to the
//! supervisor, never opens the thread view or picker itself, and keeps no copy of board data
//! between frames: each call gets the newest [`Context`].
//!
//! Selection is by [`Item`], a stable ID (`Ask(A3)`, `Question(Q2)`, a ticket ID, …), never by
//! row number, because a snapshot can arrive between any two key presses and move rows.
//! [`widgets::Cursor`] keeps a selected item across snapshots and falls back to the nearest row
//! when its item disappears.
//!
//! The shell handles a key only after the open overlay or screen, then the layout, decline it
//! (`key` returns `None`): `L` switches layout, `q` and Esc quit from the main screen. So a layout
//! may claim any other key, but should keep `j`/`k`/arrows for moving, Enter for drilling down,
//! `m` for messaging the sous about the selected item's ask, `a` for answering, `c` for jumping to
//! the selected item's cook, `s` for jumping to the sous with the item's ask typed, and `e`/`E`
//! for opening the ask's explainer and asking for a fresh one. `/` is the shell's: it asks for an
//! ID (`Q6`, `A3`, a ticket ID) and hands the item to [`Layout::select`].
//!
//! What every layout shows, and the house taste, are in the board spec (§6): waiting on you,
//! owed by the sous, cooks working and queued, done newest first with age, asks with their
//! tickets; every row names its ask (`widgets::ask_tag`); dropped asks folded away; usable at 60
//! columns; colour only on state; no counts or meters.

mod client;
mod detail;
mod digest;
mod jump;
mod keys;
mod layouts;
mod model;
mod shell;
mod widgets;
mod worker;

pub use model::{Item, Model};

use crate::{
    board::{AskId, QuestionId},
    protocol::{self, Caller},
};
use anyhow::Result;
use ratatui::{Frame, crossterm::event::KeyEvent, layout::Rect};
use std::{io::IsTerminal, path::Path};

/// What the board needs drawn or done, as a layout asks for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Show the ask's thread: its messages and events, oldest first.
    OpenThread(AskId),
    /// Show an item's full text: a ticket and its report, a message, a question and its answer.
    OpenText(Item),
    /// Open the answer picker on a question, its recommended option selected.
    Answer(QuestionId),
    /// Open the compose line for a message to the sous about an ask, starting with `text`.
    Compose {
        ask: AskId,
        text: String,
    },
    /// Show the screen of the cook working, or who worked, on the item.
    Jump(Item),
    /// Show the sous's screen, with `[A3] ` typed in its input when it is idle at an empty
    /// prompt, never submitted.
    JumpToSous(Option<AskId>),
    /// Open the ask's explainer in the browser, or ask the sous to refresh it.
    OpenExplainer(AskId),
    RefreshExplainer(AskId),
    /// Switch to the next layout.
    NextLayout,
    /// The layout handled the key locally, so the shell must skip its fallback.
    KeyHandled,
    Quit,
}

/// What a layout draws from: the newest model and the time to measure ages against.
pub struct Context<'a> {
    pub model: &'a Model,
    /// Unix seconds.
    pub now: u64,
    /// Report texts fetched from the kitchen's history, by report ID.
    pub fetched: &'a std::collections::BTreeMap<String, String>,
    /// A report whose fetch just failed, by report ID, and why; it is tried again once the
    /// head chef selects it afresh or the board reconnects.
    pub fetch_error: Option<&'a (String, String)>,
}

/// One way to arrange the main screen. See the module docs.
pub trait Layout {
    /// Draws the main screen into `area`.
    fn draw(&mut self, frame: &mut Frame, area: Rect, cx: &Context);
    /// The action for a key pressed on the main screen, or `None` to leave it to the shell.
    fn key(&mut self, key: KeyEvent, cx: &Context) -> Option<Action>;
    /// This layout's keys for the hint line, shortest first; the shell adds its own.
    fn hint(&self) -> &'static str;
    /// The item the last frame showed in full, so the shell can fetch a report it lacks.
    fn detail(&self) -> Option<Item> {
        None
    }
    /// Selects `item`'s row, unfolding or switching sections as needed, for the head chef's
    /// jump to an ID.
    fn select(&mut self, _item: &Item, _cx: &Context) -> Selected {
        Selected::No
    }
}

/// What a layout made of a jump to an item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Selected {
    /// It has no row for the item.
    No,
    /// Its row is selected.
    Row,
    /// Its row is selected and everything about it shows beside the row.
    WithDetail,
}

/// The layouts, in the order the layout key cycles through them. `as usize` indexes `ALL`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, clap::ValueEnum)]
pub enum LayoutKind {
    #[default]
    Lanes,
    Tree,
    Threads,
}
impl LayoutKind {
    const ALL: [LayoutKind; 3] = [LayoutKind::Lanes, LayoutKind::Tree, LayoutKind::Threads];
    fn build(self) -> Box<dyn Layout> {
        match self {
            LayoutKind::Lanes => layouts::lanes::new(),
            LayoutKind::Tree => layouts::tree::new(),
            LayoutKind::Threads => layouts::threads::new(),
        }
    }
    fn name(self) -> &'static str {
        match self {
            LayoutKind::Lanes => "lanes",
            LayoutKind::Tree => "tree",
            LayoutKind::Threads => "threads",
        }
    }
}

/// How `kitchen board` shows the board.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Form {
    /// The live board; jumps open in a split of the Rex session when one is named. With an
    /// ID, it opens on that item.
    Live(LayoutKind, Option<String>, Option<String>),
    Digest,
    Json,
}

/// Runs `kitchen board` for the kitchen at `home`. The live board needs a terminal; on a pipe it
/// prints the digest instead.
pub fn run(home: &Path, by: Caller, form: Form, pretty: bool) -> Result<()> {
    let out = std::io::stdout();
    let form = match form {
        Form::Live(_, _, Some(_)) if !out.is_terminal() => anyhow::bail!(
            "--select opens the live board, which needs a terminal; use --digest or --json to print the board"
        ),
        Form::Live(..) if !out.is_terminal() => Form::Digest,
        form => form,
    };
    match form {
        Form::Json => {
            let model = client::fetch(home)?;
            let digest = protocol::stamp(&digest::Digest::new(&model, crate::pause::now()))?;
            let json = if pretty {
                serde_json::to_string_pretty(&digest)?
            } else {
                serde_json::to_string(&digest)?
            };
            println!("{json}");
        }
        Form::Digest => {
            let model = client::fetch(home)?;
            let digest = digest::Digest::new(&model, crate::pause::now());
            print!("{}", digest.text(digest_width(&out)));
        }
        Form::Live(layout, rex, select) => shell::run(home, by, layout, rex, select)?,
    }
    Ok(())
}

/// The terminal's width, else `COLUMNS`, else 80.
fn digest_width(out: &std::io::Stdout) -> usize {
    let terminal = out
        .is_terminal()
        .then(|| ratatui::crossterm::terminal::size().ok())
        .flatten()
        .map(|(w, _)| usize::from(w));
    terminal
        .or_else(|| std::env::var("COLUMNS").ok()?.parse().ok())
        .unwrap_or(80)
        .max(40)
}
