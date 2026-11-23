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
//! - `shell`: the terminal, the event loop, and the screens over the tree: the header and
//!   hint line, the thread view, the full-text view, the answer picker and the compose line.
//! - `detail`: everything about one item, unabridged, for a pane beside a list.
//! - `history`: an ask's history screen: its messages and decisions, a line per ticket.
//! - `widgets`: styles and drawing helpers.
//! - `jump`: showing an agent's own screen from the board, and coming back.
//! - `keys`: the thread that reads the terminal, so a closed one can never hold up the board.
//! - `tree`: the main screen: the ranked ask tree with questions and work under their asks,
//!   and the selected row's detail beside it when wide.
//!
//! # The main screen
//!
//! `tree` renders the model into the area between the shell's header and hint line, and turns
//! a key press there into an [`Action`] for the shell to carry out. It never talks to the
//! supervisor, never opens the thread view or picker itself, and keeps no copy of board data
//! between frames: each call gets the newest [`Context`].
//!
//! Selection is by [`Item`], a stable ID (`Ask(A3)`, `Question(Q2)`, a ticket ID, …), never by
//! row number, because a snapshot can arrive between any two key presses and move rows.
//!
//! The shell handles a key only after the open overlay or screen, then the tree, decline it:
//! `/` asks for an ID (`Q6`, `A3`, a ticket ID) and hands the item to the tree's `select`, and
//! `q` and Esc quit from the main screen.
//!
//! What the board shows, and the house taste, are in the board spec (§6): waiting on you,
//! owed by the sous, cooks working and queued, done newest first with age, asks with their
//! tickets; every row names its ask (`widgets::ask_tag`); done and dropped asks folded into a done row under their parent; usable at 60
//! columns; colour only on state; no counts or meters.

mod client;
mod detail;
mod digest;
mod history;
mod jump;
mod keys;
mod model;
mod shell;
mod tree;
mod widgets;
mod worker;

pub use model::{Item, Model};

use crate::{
    board::{AskId, QuestionId},
    protocol::{self, Caller},
};
use anyhow::Result;
use std::{io::IsTerminal, path::Path};

/// What the board needs drawn or done, as the tree asks for it.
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
    /// The key was handled, so the shell must skip its fallback.
    KeyHandled,
    Quit,
}

/// What the tree draws from: the newest model and the time to measure ages against.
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

/// How `kitchen board` shows the board.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Form {
    /// The live board; jumps open in a split of the Rex session when one is named. With an
    /// ID, it opens on that item.
    Live(Option<String>, Option<String>),
    Digest,
    Json,
}

/// Runs `kitchen board` for the kitchen at `home`. The live board needs a terminal; on a pipe it
/// prints the digest instead.
pub fn run(home: &Path, by: Caller, form: Form, pretty: bool) -> Result<()> {
    let out = std::io::stdout();
    let form = match form {
        Form::Live(_, Some(_)) if !out.is_terminal() => anyhow::bail!(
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
        Form::Live(rex, select) => shell::run(home, by, rex, select)?,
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
