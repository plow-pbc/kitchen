//! The board's connection to its supervisor: one snapshot for the digest, a live subscription
//! that reconnects on its own, and the head chef's two writes.
//!
//! The live subscription runs on its own thread and only ever sends whole models to the shell,
//! so a slow parse or a dead supervisor never blocks a key press. When the stream ends it says so
//! once, then retries until a supervisor answers again; the fresh snapshot ends the outage.

use super::model::Model;
use crate::{
    board::{AskId, QuestionId, Reply},
    protocol::{self, Caller, Request},
};
use anyhow::{Context, Result, bail};
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    sync::mpsc::Sender,
    thread,
    time::Duration,
};

/// How long the live board waits between attempts to reach a supervisor that went away.
const RETRY: Duration = Duration::from_millis(500);

/// What the live subscription tells the shell.
pub enum Feed {
    Snapshot(Box<Model>),
    /// The stream ended or could not start; the board shows its last snapshot as stale.
    Lost(String),
}

/// The board as it is now. Errors say how to open the kitchen or turn the board on.
pub fn fetch(home: &Path) -> Result<Model> {
    Model::from_snapshot(crate::platform::request(home, &Request::Snapshot)?)
}

/// Streams snapshots from `home`'s supervisor to `feed` for as long as the receiver lives.
pub fn subscribe<T: From<Feed> + Send + 'static>(home: PathBuf, feed: Sender<T>) {
    thread::spawn(move || {
        // Whether the shell has been told the stream is down since its last snapshot.
        let mut down = false;
        loop {
            match connect(&home).and_then(|socket| read(socket, &feed, &mut down)) {
                Ok(()) => return,
                Err(error) if !down => {
                    down = true;
                    if feed.send(Feed::Lost(format!("{error:#}")).into()).is_err() {
                        return;
                    }
                }
                Err(_) => {}
            }
            thread::sleep(RETRY);
        }
    });
}

fn connect(home: &Path) -> Result<UnixStream> {
    let path = crate::runtime::socket_path(home, "control.sock")?;
    let mut socket = UnixStream::connect(&path).with_context(|| {
        format!(
            "the kitchen's supervisor is not answering at {}",
            path.display()
        )
    })?;
    let mut line = protocol::stamp(&Request::Subscribe)?.to_string();
    line.push('\n');
    socket.write_all(line.as_bytes())?;
    Ok(socket)
}

/// Forwards each snapshot on `socket`. Returns `Ok` only when the shell has gone away.
fn read<T: From<Feed>>(socket: UnixStream, feed: &Sender<T>, down: &mut bool) -> Result<()> {
    for line in BufReader::new(socket).lines() {
        let model = Model::from_snapshot(protocol::decode_response(&line?)?)?;
        if feed.send(Feed::Snapshot(Box::new(model)).into()).is_err() {
            return Ok(());
        }
        *down = false;
    }
    bail!("the kitchen's supervisor closed the board stream")
}

/// Sends the head chef's answer to a question. The supervisor queues it to the sous.
pub fn answer(home: &Path, by: &Caller, question: QuestionId, reply: Reply) -> Result<()> {
    crate::platform::request(
        home,
        &Request::QuestionAnswer {
            question,
            reply,
            by: by.clone(),
        },
    )?;
    Ok(())
}

/// Posts the head chef's message in an ask's thread. The supervisor queues it to the sous.
pub fn message(home: &Path, by: &Caller, ask: AskId, text: String) -> Result<()> {
    crate::platform::request(
        home,
        &Request::AskMessage {
            ask,
            text,
            request_id: None,
            by: by.clone(),
        },
    )?;
    Ok(())
}

/// Asks for the command that shows agent `name` through viewer `viewer`, with `prefix` typed
/// in its input when that is safe. Returns the command and whether it was typed.
pub fn jump(
    home: &Path,
    name: &str,
    viewer: &str,
    prefix: Option<String>,
) -> Result<(Vec<String>, bool)> {
    let answer = crate::platform::request(
        home,
        &Request::Jump {
            name: name.into(),
            viewer: viewer.into(),
            prefix,
        },
    )?;
    let command = serde_json::from_value(answer["jump"].clone())
        .context("the supervisor sent no jump command")?;
    Ok((command, answer["typed"] == true))
}

/// A report's full text, from the snapshot while unread, else from the kitchen's history.
/// `id` is the report ID a thread entry names.
pub fn report_text(home: &Path, model: &Model, id: &str) -> Result<String> {
    if let Some(report) = model.reports.iter().find(|r| id.starts_with(&r.id)) {
        return Ok(report.text.clone());
    }
    let status = crate::platform::request(home, &Request::Status { full: true })?;
    let text = status["reports"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|r| {
            r["id"]
                .as_str()
                .is_some_and(|prefix| id.starts_with(prefix))
        })
        .and_then(|r| r["text"].as_str())
        .context("that report is no longer in the kitchen's history")?;
    Ok(super::model::plain(text))
}
