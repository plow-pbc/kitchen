//! The board's connection to its supervisor: one snapshot for the digest, a live subscription
//! that reconnects on its own, and the head chef's two writes.
//!
//! The live subscription runs on its own thread and only ever hands whole models to the shell,
//! newest only, so a slow parse or a dead supervisor never blocks a key press. When the stream
//! ends, sends no first board, or goes quiet while its supervisor stops answering, it says so
//! once, then retries until a supervisor answers again; the fresh snapshot ends the outage.

use super::{jump::Tag, model::Model};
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

/// How long the stream may stay silent before the board checks on it.
#[derive(Clone, Copy)]
struct Deadlines {
    /// For the first snapshot, which a healthy supervisor sends at once.
    first: Duration,
    /// Between snapshots, which come only with changes; then the supervisor is asked to answer.
    quiet: Duration,
    /// For that answer.
    probe: Duration,
}
const DEADLINES: Deadlines = Deadlines {
    first: Duration::from_secs(3),
    quiet: Duration::from_secs(10),
    probe: Duration::from_secs(2),
};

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
/// A stream that sends nothing counts as lost once its supervisor stops answering too.
pub fn subscribe(home: PathBuf, inbox: Mailbox) {
    subscribe_within(home, inbox, DEADLINES);
}

fn subscribe_within(home: PathBuf, inbox: Mailbox, deadlines: Deadlines) {
    let socket = crate::runtime::socket_path(&home, "control.sock");
    thread::spawn(move || {
        let socket = match socket {
            Ok(socket) => socket,
            Err(error) => return post(&inbox, Feed::Lost(format!("{error:#}"))),
        };
        // Whether the shell has been told the stream is down since its last snapshot.
        let mut down = false;
        while Arc::strong_count(&inbox) > 1 {
            let stream = connect(&socket, &Request::Subscribe)
                .and_then(|stream| read(stream, &socket, &inbox, &mut down, deadlines));
            if let Err(error) = stream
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

/// Opens a connection to the supervisor at `socket` and sends `request` on it.
fn connect(socket: &Path, request: &Request) -> Result<UnixStream> {
    let mut stream = UnixStream::connect(socket).with_context(|| {
        format!(
            "the kitchen's supervisor is not answering at {}",
            socket.display()
        )
    })?;
    let mut line = protocol::stamp(request)?.to_string();
    line.push('\n');
    stream.write_all(line.as_bytes())?;
    Ok(stream)
}

/// The board revision of the supervisor at `socket`, if it answers within `timeout`. One from
/// before revisions were named answers 0, which no stream is behind.
fn probe(socket: &Path, timeout: Duration) -> Result<u64> {
    let stream = connect(socket, &Request::Wake)?;
    stream.set_read_timeout(Some(timeout))?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line)?;
    Ok(protocol::decode_response(&line)?["board_revision"]
        .as_u64()
        .unwrap_or(0))
}

/// Posts each snapshot on `stream`. Returns `Ok` only when the shell has gone away.
fn read(
    stream: UnixStream,
    socket: &Path,
    inbox: &Mailbox,
    down: &mut bool,
    deadlines: Deadlines,
) -> Result<()> {
    stream.set_read_timeout(Some(deadlines.first))?;
    let mut reader = BufReader::new(stream);
    let mut line = Vec::new();
    let mut first = true;
    // The revision of the newest snapshot this stream brought.
    let mut seen = 0;
    loop {
        // A timed-out read keeps what it got in `line`, so a slow line still arrives whole.
        match reader.read_until(b'\n', &mut line) {
            Ok(0) => bail!("the kitchen's supervisor closed the board stream"),
            Ok(_) => {
                let text = String::from_utf8_lossy(&line);
                let model = Model::from_snapshot(protocol::decode_response(&text)?)?;
                seen = model.revision;
                line.clear();
                if first {
                    reader.get_ref().set_read_timeout(Some(deadlines.quiet))?;
                    first = false;
                }
                post(inbox, Feed::Snapshot(Box::new(model)));
                *down = false;
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                if first {
                    bail!("the kitchen's supervisor sent no board after connecting");
                }
                // Quiet only means nothing changed while the supervisor still answers and has
                // changed nothing this stream didn't bring; otherwise subscribe afresh.
                let current = probe(socket, deadlines.probe)
                    .context("the kitchen's supervisor stopped answering")?;
                if current > seen {
                    bail!("the board stream stopped at revision {seen} of {current}");
                }
            }
            Err(error) => return Err(error.into()),
        }
        if Arc::strong_count(inbox) == 1 {
            return Ok(());
        }
    }
}

/// Sends the head chef's answer to a question. The supervisor queues it to the sous.
/// Each write names `history`, the board its IDs were read from.
pub fn answer(
    home: &Path,
    by: &Caller,
    history: &str,
    question: QuestionId,
    reply: Reply,
) -> Result<()> {
    crate::platform::request(
        home,
        &Request::QuestionAnswer {
            question,
            reply,
            by: by.clone(),
            history: Some(history.into()),
        },
    )?;
    Ok(())
}

/// Posts the head chef's message in an ask's thread. The supervisor queues it to the sous.
pub fn message(
    home: &Path,
    by: &Caller,
    history: &str,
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
            history: Some(history.into()),
        },
    )?;
    Ok(())
}

/// Asks for the command that shows agent `name` through viewer `viewer`. Returns none when the
/// supervisor brought the agent's own Rex tab forward instead.
pub fn jump(home: &Path, name: &str, viewer: &str) -> Result<Option<Vec<String>>> {
    let answer = crate::platform::request(
        home,
        &Request::Jump {
            name: name.into(),
            viewer: viewer.into(),
        },
    )?;
    match answer.get("jump") {
        Some(command) => Ok(Some(serde_json::from_value(command.clone())?)),
        None if answer.get("focused").is_some() => Ok(None),
        None => bail!("the supervisor sent no jump command"),
    }
}

/// Asks for `[ask] ` in the sous's input. Returns whether it was typed, or none while `viewer`
/// doesn't show the sous yet. `last` is the board's last try, which the viewer reports on.
pub fn tag_sous(
    home: &Path,
    by: &Caller,
    tag: &Tag,
    viewer: Option<&str>,
    last: bool,
) -> Result<Option<bool>> {
    let answer = crate::platform::request(
        home,
        &Request::TagSous {
            ask: tag.ask,
            viewer: viewer.map(String::from),
            check: false,
            last,
            by: by.clone(),
            history: Some(tag.history.clone()),
        },
    )?;
    Ok((answer["viewing"] == true).then(|| answer["typed"] == true))
}

/// How long a new viewer has to show the sous, its screen settled, before the board stops
/// asking for its tag.
const VIEWER_ARRIVES: Duration = Duration::from_secs(3);

/// `tag_sous` for viewer `viewer`, asked again until it is typed or the time is up: a viewer
/// takes a moment to arrive, and the sous redraws when one does. Each try types only when
/// every check passes, so the tag is typed at most once.
pub fn tag_when_viewing(home: &Path, by: &Caller, tag: &Tag, viewer: &str) -> Result<Option<bool>> {
    let deadline = std::time::Instant::now() + VIEWER_ARRIVES;
    loop {
        let last = std::time::Instant::now() >= deadline;
        let typed = tag_sous(home, by, tag, Some(viewer), last)?;
        if typed == Some(true) || last {
            return Ok(typed);
        }
        thread::sleep(Duration::from_millis(150));
    }
}

/// For a sous in its own Rex tab, whether its tag would be typed if the tab came forward now;
/// none for a sous in the kitchen's sessions. Types nothing and moves nothing.
pub fn check_tag(home: &Path, by: &Caller, tag: &Tag) -> Result<Option<bool>> {
    let answer = crate::platform::request(
        home,
        &Request::TagSous {
            ask: tag.ask,
            viewer: None,
            check: true,
            last: false,
            by: by.clone(),
            history: Some(tag.history.clone()),
        },
    )?;
    Ok((answer["own_tab"] == true).then(|| answer["would_type"] == true))
}

/// Ends every board viewer nobody is attached to. Quick, so a board can ask on its way out.
pub fn sweep_views(home: &Path) -> Result<()> {
    crate::platform::request_timeout(home, &Request::SweepViews, Duration::from_secs(2))?;
    Ok(())
}

/// Ends viewer `viewer`, whether or not it ever opened.
pub fn end_view(home: &Path, viewer: &str) -> Result<()> {
    let request = Request::EndView {
        viewer: viewer.into(),
    };
    crate::platform::request_timeout(home, &request, Duration::from_secs(1))?;
    Ok(())
}

/// Asks the sous, as a head-chef message, to refresh ask `ask`'s explainer.
pub fn refresh_explainer(home: &Path, by: &Caller, history: &str, ask: AskId) -> Result<()> {
    let request = Request::AskRefreshExplainer {
        ask,
        by: by.clone(),
        history: Some(history.into()),
    };
    crate::platform::request(home, &request)?;
    Ok(())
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
    use std::os::unix::net::UnixListener;

    fn model(revision: u64) -> Feed {
        Feed::Snapshot(Box::new(Model {
            revision,
            ..Model::default()
        }))
    }

    /// A supervisor stand-in on `home`'s socket. Its nth subscriber gets one snapshot of
    /// revision `boards[n]`, or none past the end; a wake gets `revision`, or no answer when
    /// none. Every connection then stays open and silent.
    fn supervisor(home: &Path, boards: &[u64], revision: Option<u64>) -> UnixListener {
        // The board's stream finds the socket from this thread's test runtime folder too.
        let socket = crate::runtime::socket_path(home, "control.sock").unwrap();
        let _ = std::fs::remove_file(&socket);
        let listener = UnixListener::bind(&socket).unwrap();
        let server = listener.try_clone().unwrap();
        let state = super::super::model::tests::state();
        let snapshots: Vec<_> = boards
            .iter()
            .map(|r| protocol::stamped_line(&state.snapshot(*r, &Default::default()).unwrap()))
            .collect::<Result<_>>()
            .unwrap();
        thread::spawn(move || {
            let mut open = Vec::new();
            let mut subscribers = 0;
            for mut stream in server.incoming().flatten() {
                let mut request = String::new();
                BufReader::new(&stream).read_line(&mut request).unwrap();
                if request.contains("subscribe") {
                    if let Some(snapshot) = snapshots.get(subscribers) {
                        stream.write_all(snapshot.as_bytes()).unwrap();
                    }
                    subscribers += 1;
                } else if let Some(revision) = revision {
                    let answer = serde_json::json!({"ok": true, "board_revision": revision});
                    writeln!(stream, "{}", protocol::stamp(&answer).unwrap()).unwrap();
                }
                open.push(stream);
            }
        });
        listener
    }

    const FAST: Deadlines = Deadlines {
        first: Duration::from_millis(200),
        quiet: Duration::from_millis(200),
        probe: Duration::from_millis(200),
    };

    /// What the inbox holds after `wait`.
    fn after(home: &Path, wait: Duration) -> Vec<Feed> {
        let inbox = Mailbox::default();
        subscribe_within(home.to_path_buf(), inbox.clone(), FAST);
        thread::sleep(wait);
        inbox.lock().unwrap().take()
    }

    fn lost(feeds: &[Feed]) -> Option<&str> {
        feeds.iter().find_map(|f| match f {
            Feed::Lost(why) => Some(why.as_str()),
            Feed::Snapshot(_) => None,
        })
    }

    #[test]
    fn a_stream_that_never_sends_its_first_board_is_lost() {
        let home = tempfile::tempdir().unwrap();
        let _supervisor = supervisor(home.path(), &[], Some(1));
        let feeds = after(home.path(), Duration::from_millis(800));
        assert!(
            lost(&feeds).unwrap().contains("sent no board"),
            "{:?}",
            lost(&feeds)
        );
    }

    #[test]
    fn a_quiet_stream_is_lost_only_once_its_supervisor_stops_answering() {
        let home = tempfile::tempdir().unwrap();
        let _supervisor = supervisor(home.path(), &[1], Some(1));
        let feeds = after(home.path(), Duration::from_millis(1000));
        assert!(
            matches!(&feeds[..], [Feed::Snapshot(_)]),
            "quiet but answering is live"
        );

        let home = tempfile::tempdir().unwrap();
        let _supervisor = supervisor(home.path(), &[1], None);
        let feeds = after(home.path(), Duration::from_millis(1000));
        assert!(lost(&feeds).is_some_and(|why| why.contains("stopped answering")));
    }

    #[test]
    fn a_stream_left_behind_by_a_healthy_supervisor_subscribes_again() {
        // The first subscription stops at revision 1 while the supervisor is at 5; the next
        // one brings revision 5.
        let home = tempfile::tempdir().unwrap();
        let _supervisor = supervisor(home.path(), &[1, 5], Some(5));
        let inbox = Mailbox::default();
        subscribe_within(home.path().to_path_buf(), inbox.clone(), FAST);
        thread::sleep(Duration::from_millis(450));
        let feeds = inbox.lock().unwrap().take();
        assert!(
            lost(&feeds).is_some_and(|why| why.contains("stopped at revision 1 of 5")),
            "{:?}",
            lost(&feeds)
        );
        thread::sleep(Duration::from_millis(1200));
        let feeds = inbox.lock().unwrap().take();
        assert!(
            matches!(&feeds[..], [Feed::Snapshot(m)] if m.revision == 5),
            "{:?}",
            lost(&feeds)
        );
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
