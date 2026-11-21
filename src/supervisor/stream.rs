//! The control socket's connections and the subscribers to live board snapshots.
//!
//! Every connection gets its own thread, which reads the one request line, hands the decoded
//! request to the supervisor's loop over a channel, and writes the answer, each under a
//! deadline. So a client that sends nothing, sends half a line or never reads can only hold up
//! its own thread; the supervisor's loop never touches a client socket.
//!
//! A subscribing connection's thread becomes that subscriber's writer. It owns a latest-only
//! mailbox: the supervisor replaces the waiting snapshot after each saved change, so a slow
//! reader skips revisions instead of queueing them, and a reader that stops reading is dropped
//! when a write misses its deadline.

use crate::protocol::{self, Request};
use anyhow::Result;
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    io::{BufRead, BufReader, Read, Write},
    os::unix::net::{UnixListener, UnixStream},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

/// How long a client has to send its request line.
const READ_DEADLINE: Duration = Duration::from_secs(2);
/// How long one answer or snapshot may take to write before the client is dropped.
pub(super) const WRITE_DEADLINE: Duration = Duration::from_secs(1);
/// The longest request line read; requests are small JSON objects.
const MAX_REQUEST: u64 = 1 << 20;

/// A decoded request waiting for the supervisor's answer.
pub(super) struct Call {
    pub request: Request,
    pub reply: mpsc::Sender<Reply>,
    /// Signalled once a `Reply::Answer` has been written, so a closing supervisor can wait for
    /// its last answer to leave before the process exits.
    pub written: mpsc::Receiver<()>,
}

pub(super) enum Reply {
    Answer(Value),
    Subscribed(Arc<Mailbox>),
}

/// Accepts connections on `listener` for as long as the process runs, one thread each.
pub(super) fn accept(listener: UnixListener, calls: mpsc::Sender<Call>, kitchen: String) {
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let calls = calls.clone();
            let kitchen = kitchen.clone();
            thread::spawn(move || serve(&stream, &calls, &kitchen));
        }
    });
}

fn serve(stream: &UnixStream, calls: &mpsc::Sender<Call>, kitchen: &str) {
    let answer = (|| -> Result<Option<Reply>> {
        stream.set_read_timeout(Some(READ_DEADLINE))?;
        let mut line = String::new();
        BufReader::new(stream.take(MAX_REQUEST)).read_line(&mut line)?;
        let (reply, answer) = mpsc::channel();
        let (written, done) = mpsc::channel();
        let call = Call {
            request: protocol::decode_request(&line, kitchen)?,
            reply,
            written: done,
        };
        // The supervisor is shutting down when its end of the channel is gone.
        if calls.send(call).is_err() {
            return Ok(None);
        }
        let reply = answer.recv().ok();
        if let Some(Reply::Answer(value)) = &reply {
            write_line(stream, value)?;
            let _ = written.send(());
            return Ok(None);
        }
        Ok(reply)
    })();
    match answer {
        Ok(Some(Reply::Subscribed(mailbox))) => mailbox.deliver(stream),
        Ok(_) => {}
        Err(error) => {
            let _ = write_line(stream, &json!({"error": format!("{error:#}")}));
        }
    }
}

fn write_line(stream: &UnixStream, value: &Value) -> Result<()> {
    let mut line = protocol::stamp(value)?.to_string();
    line.push('\n');
    write_within(stream, line.as_bytes())?;
    Ok(())
}

/// Writes all of `bytes` within `WRITE_DEADLINE`. A socket timeout alone restarts with every
/// partial write, so a reader that drains a little at a time could hold a writer forever.
fn write_within(mut stream: &UnixStream, mut bytes: &[u8]) -> std::io::Result<()> {
    let deadline = Instant::now() + WRITE_DEADLINE;
    while !bytes.is_empty() {
        let left = deadline
            .checked_duration_since(Instant::now())
            .filter(|left| !left.is_zero())
            .ok_or(std::io::ErrorKind::TimedOut)?;
        stream.set_write_timeout(Some(left))?;
        match stream.write(bytes)? {
            0 => return Err(std::io::ErrorKind::WriteZero.into()),
            n => bytes = &bytes[n..],
        }
    }
    Ok(())
}

/// One subscriber's latest snapshot line, waiting for its writer.
#[derive(Default)]
pub(super) struct Mailbox {
    latest: Mutex<Option<Arc<str>>>,
    changed: Condvar,
    closed: AtomicBool,
}
impl Mailbox {
    /// Replaces any snapshot the writer hasn't sent yet.
    fn put(&self, line: Arc<str>) {
        *self
            .latest
            .lock()
            .expect("invariant: no panic holds the lock") = Some(line);
        self.changed.notify_one();
    }
    fn closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed)
    }
    /// Writes each newest snapshot to `stream` until a write fails or misses its deadline.
    fn deliver(&self, stream: &UnixStream) {
        loop {
            let line = {
                let mut latest = self
                    .latest
                    .lock()
                    .expect("invariant: no panic holds the lock");
                loop {
                    if let Some(line) = latest.take() {
                        break line;
                    }
                    latest = self
                        .changed
                        .wait(latest)
                        .expect("invariant: no panic holds the lock");
                }
            };
            if write_within(stream, line.as_bytes()).is_err() {
                self.closed.store(true, Ordering::Relaxed);
                return;
            }
        }
    }
}

/// The supervisor's subscribers and its change counter. Interior mutability lets `save`, which
/// only reads the supervisor, publish.
#[derive(Default)]
pub(super) struct Hub {
    subscribers: RefCell<Vec<Arc<Mailbox>>>,
    revision: Cell<u64>,
}
impl Hub {
    /// Adds a subscriber whose first message is `snapshot` of the current revision.
    pub fn subscribe(&self, snapshot: impl FnOnce(u64) -> Result<Value>) -> Result<Arc<Mailbox>> {
        let mailbox = Arc::new(Mailbox::default());
        mailbox.put(line(snapshot(self.revision.get())?)?);
        self.subscribers.borrow_mut().push(mailbox.clone());
        Ok(mailbox)
    }
    /// Counts a saved change and gives every live subscriber the snapshot after it. Builds the
    /// snapshot only when someone is listening.
    pub fn publish(&self, snapshot: impl FnOnce(u64) -> Result<Value>) -> Result<()> {
        let mut subscribers = self.subscribers.borrow_mut();
        subscribers.retain(|s| !s.closed());
        let revision = self.revision.get() + 1;
        self.revision.set(revision);
        if subscribers.is_empty() {
            return Ok(());
        }
        let line = line(snapshot(revision)?)?;
        for subscriber in subscribers.iter() {
            subscriber.put(line.clone());
        }
        Ok(())
    }
}

fn line(snapshot: Value) -> Result<Arc<str>> {
    let mut line = protocol::stamp(&snapshot)?.to_string();
    line.push('\n');
    Ok(line.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(revision: u64) -> Result<Value> {
        Ok(json!({"revision": revision}))
    }

    #[test]
    fn a_subscriber_gets_only_the_newest_snapshot_it_has_not_read() {
        let hub = Hub::default();
        let mailbox = hub.subscribe(snapshot).unwrap();
        for _ in 0..3 {
            hub.publish(snapshot).unwrap();
        }
        let waiting = mailbox.latest.lock().unwrap().take().unwrap();
        let waiting: Value = serde_json::from_str(&waiting).unwrap();
        assert_eq!(waiting["revision"], 3);
        assert_eq!(waiting["version"], protocol::VERSION);
        assert!(mailbox.latest.lock().unwrap().is_none());
    }

    #[test]
    fn a_closed_subscriber_is_dropped_and_publishing_alone_builds_nothing() {
        let hub = Hub::default();
        let mailbox = hub.subscribe(snapshot).unwrap();
        mailbox.closed.store(true, Ordering::Relaxed);
        hub.publish(|_| panic!("no subscriber should need a snapshot"))
            .unwrap();
        assert!(hub.subscribers.borrow().is_empty());
        assert_eq!(hub.revision.get(), 1);
    }
}
