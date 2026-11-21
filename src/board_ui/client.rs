//! The board's connection to its supervisor: one snapshot for the digest, a live subscription
//! that reconnects on its own, and the head chef's two writes.
//!
//! The live subscription runs on its own thread and only ever hands whole models to the shell,
//! newest only, so a slow parse or a dead supervisor never blocks a key press. When the stream ends it says so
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
    sync::{Arc, Mutex},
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

/// What the stream has said since the shell last looked. A snapshot replaces any older one,
/// so a shell that falls behind skips to the newest board instead of queueing them.
#[derive(Default)]
pub struct Inbox {
    model: Option<Box<Model>>,
    lost: Option<String>,
}
impl Inbox {
    fn put(&mut self, feed: Feed) {
        match feed {
            Feed::Snapshot(model) => {
                self.model = Some(model);
                self.lost = None;
            }
            Feed::Lost(why) => self.lost = Some(why),
        }
    }
    /// The newest snapshot, then the outage that followed it, if any.
    pub fn take(&mut self) -> Vec<Feed> {
        let model = self.model.take().map(Feed::Snapshot);
        model
            .into_iter()
            .chain(self.lost.take().map(Feed::Lost))
            .collect()
    }
}
pub type Mailbox = Arc<Mutex<Inbox>>;

/// The board as it is now. Errors say how to open the kitchen or turn the board on.
pub fn fetch(home: &Path) -> Result<Model> {
    Model::from_snapshot(crate::platform::request(home, &Request::Snapshot)?)
}

/// Streams snapshots from `home`'s supervisor into `inbox` for as long as the shell holds it.
pub fn subscribe(home: PathBuf, inbox: Mailbox) {
    thread::spawn(move || {
        // Whether the shell has been told the stream is down since its last snapshot.
        let mut down = false;
        while Arc::strong_count(&inbox) > 1 {
            if let Err(error) = connect(&home).and_then(|socket| read(socket, &inbox, &mut down))
                && !down
            {
                down = true;
                post(&inbox, Feed::Lost(format!("{error:#}")));
            }
            thread::sleep(RETRY);
        }
    });
}

fn post(inbox: &Mailbox, feed: Feed) {
    inbox
        .lock()
        .expect("invariant: no panic holds the inbox lock")
        .put(feed);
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

/// Posts each snapshot on `socket`. Returns `Ok` only when the shell has gone away.
fn read(socket: UnixStream, inbox: &Mailbox, down: &mut bool) -> Result<()> {
    for line in BufReader::new(socket).lines() {
        let model = Model::from_snapshot(protocol::decode_response(&line?)?)?;
        if Arc::strong_count(inbox) == 1 {
            return Ok(());
        }
        post(inbox, Feed::Snapshot(Box::new(model)));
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
pub fn message(
    home: &Path,
    by: &Caller,
    ask: AskId,
    text: String,
    request_id: String,
) -> Result<()> {
    crate::platform::request(
        home,
        &Request::AskMessage {
            ask,
            text,
            request_id: Some(request_id),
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

/// A report's full text from the kitchen's history. `id` is the report ID a thread entry names.
pub fn report_text(home: &Path, id: &str) -> Result<String> {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn model(revision: u64) -> Feed {
        Feed::Snapshot(Box::new(Model {
            revision,
            ..Model::default()
        }))
    }

    #[test]
    fn the_inbox_keeps_only_the_newest_snapshot_and_a_later_outage() {
        let mut inbox = Inbox::default();
        for revision in 1..=3 {
            inbox.put(model(revision));
        }
        inbox.put(Feed::Lost("gone".into()));
        let taken = inbox.take();
        assert!(matches!(&taken[..], [Feed::Snapshot(m), Feed::Lost(_)] if m.revision == 3));
        assert!(inbox.take().is_empty());
        // A snapshot after an outage ends it.
        inbox.put(Feed::Lost("gone".into()));
        inbox.put(model(4));
        assert!(matches!(&inbox.take()[..], [Feed::Snapshot(_)]));
    }
}
