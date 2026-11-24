//! The control socket's connections and the subscribers to live board snapshots.
//!
//! Every connection gets its own thread, which reads the one request line, hands the decoded
//! request to the supervisor's loop over a channel, and writes the answer, each under a
//! deadline. So a client that sends nothing, sends half a line or never reads can only hold up
//! its own thread; the supervisor's loop never touches a client socket.
//!
//! At most `MAX_CONNECTIONS` are served at once, and the supervisor's channel holds at most that
//! many waiting calls, so a flood of clients is turned away rather than piling up threads.
//!
//! A subscribing connection's thread becomes that subscriber's writer. It owns a latest-only
//! mailbox: the supervisor replaces the waiting snapshot after each saved change, so a slow
//! reader skips revisions instead of queueing them, and a reader that stops reading is dropped
//! when a write misses its deadline. An idle writer checks every second whether its client has
//! gone, so a subscriber that disconnects quietly doesn't keep its thread.

use crate::protocol::{self, MAX_REQUEST, Request};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    io::{ErrorKind, Read, Write},
    os::unix::net::{UnixListener, UnixStream},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

/// How long a client has, from connecting, to send its whole request line.
const READ_DEADLINE: Duration = Duration::from_secs(2);
/// How long one answer or snapshot may take to write before the client is dropped.
pub(super) const WRITE_DEADLINE: Duration = Duration::from_secs(1);
/// Connections served at once, subscribers included. Past this, a new connection gets a busy
/// answer and is closed, so a flood of clients can't exhaust threads or memory.
pub(super) const MAX_CONNECTIONS: usize = 64;
/// Subscribers at once, well under `MAX_CONNECTIONS`, so open boards can never take the slots
/// the CLI needs.
const MAX_SUBSCRIBERS: usize = 16;
/// How often an idle subscriber's writer checks whether its client has gone.
const IDLE_CHECK: Duration = Duration::from_secs(1);
/// How long the acceptor waits after a failed accept, so a lasting failure (out of file
/// descriptors, say) doesn't spin.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);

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

/// The supervisor's end of the channel: at most `MAX_CONNECTIONS` calls wait, one per
/// connection.
pub(super) fn channel() -> (mpsc::SyncSender<Call>, mpsc::Receiver<Call>) {
    mpsc::sync_channel(MAX_CONNECTIONS)
}

/// Accepts connections on `listener` for as long as the process runs, one thread each, up to
/// `MAX_CONNECTIONS` at once. With `board`, the kitchen keeps a board.
pub(super) fn accept(
    listener: UnixListener,
    calls: mpsc::SyncSender<Call>,
    kitchen: String,
    board: bool,
) -> Result<()> {
    let version = protocol::VERSION;
    let open = Arc::new(AtomicUsize::new(0));
    thread::Builder::new()
        .name("accept".into())
        .spawn(move || {
            loop {
                let stream = match listener.accept() {
                    Ok((stream, _)) => stream,
                    Err(error) => {
                        eprintln!("could not accept a control connection: {error}");
                        thread::sleep(ACCEPT_BACKOFF);
                        continue;
                    }
                };
                if open.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
                    open.fetch_sub(1, Ordering::SeqCst);
                    refuse(
                        &stream,
                        version,
                        "the supervisor is serving too many connections; retry",
                    );
                    continue;
                }
                let (calls, kitchen, slot) = (calls.clone(), kitchen.clone(), open.clone());
                let worker = thread::Builder::new()
                    .name("connection".into())
                    .spawn(move || {
                        serve(&stream, &calls, &kitchen, board);
                        slot.fetch_sub(1, Ordering::SeqCst);
                    });
                // The stream moved into the closure is dropped with it, closing the connection.
                if let Err(error) = worker {
                    open.fetch_sub(1, Ordering::SeqCst);
                    eprintln!("could not start a connection thread: {error}");
                }
            }
        })?;
    Ok(())
}

/// Answers a connection that won't be served, without waiting on it.
fn refuse(stream: &UnixStream, version: u64, reason: &str) {
    if let Ok(line) = protocol::stamp_as(&json!({"error": reason}), version) {
        let _ = stream.set_nonblocking(true);
        let _ = (&*stream).write_all(format!("{line}\n").as_bytes());
    }
}

fn serve(stream: &UnixStream, calls: &mpsc::SyncSender<Call>, kitchen: &str, board: bool) {
    let version = protocol::VERSION;
    // An error before the answer is the client's answer; once writing starts, a failure just
    // closes the connection, so a partial answer is never followed by an error frame.
    let line = match read_request(stream) {
        Ok(line) => line,
        Err(error) => {
            let _ = write_line(stream, version, &json!({"error": format!("{error:#}")}));
            return;
        }
    };
    // A client that checks versions but predates this kitchen's can't read the answer, so it
    // would take work that was done for a failure and send it again; to a board kitchen, that
    // can mean new asks. It is refused before anything changes, in its own version. A client
    // that sends none checks none. With the board off the kitchen answers as main does.
    let sent = serde_json::from_str::<Value>(&line)
        .ok()
        .and_then(|value| protocol::version_of(&value, "request").ok())
        .unwrap_or(0);
    if board && (1..version).contains(&sent) {
        let _ = write_line(
            stream,
            sent,
            &json!({"error": format!(
                "UNSUPPORTED: this kitchen keeps a board, which this kitchen binary is too old for (it reads up to format version {sent}). Nothing was done. Run kitchen update, then send again."
            )}),
        );
        return;
    }
    let request = match protocol::decode_request(&line, kitchen) {
        Ok(request) => request,
        Err(error) => {
            let _ = write_line(stream, version, &json!({"error": format!("{error:#}")}));
            return;
        }
    };
    let (reply, answer) = mpsc::channel();
    let (written, done) = mpsc::channel();
    let call = Call {
        request,
        reply,
        written: done,
    };
    match calls.try_send(call) {
        Ok(()) => {}
        Err(mpsc::TrySendError::Full(_)) => {
            let _ = write_line(
                stream,
                version,
                &json!({"error": "the supervisor is busy; retry"}),
            );
            return;
        }
        // The supervisor is shutting down.
        Err(mpsc::TrySendError::Disconnected(_)) => return,
    }
    match answer.recv() {
        Ok(Reply::Answer(value)) => {
            if write_line(stream, version, &value).is_ok() {
                let _ = written.send(());
            }
        }
        Ok(Reply::Subscribed(mailbox)) => mailbox.deliver(stream),
        Err(_) => {}
    }
}

/// Reads one request line, newline required, within `READ_DEADLINE` of connecting and
/// `MAX_REQUEST` bytes.
fn read_request(mut stream: &UnixStream) -> Result<String> {
    let deadline = Instant::now() + READ_DEADLINE;
    let mut line = Line::default();
    let mut chunk = [0u8; 4096];
    loop {
        let left = deadline
            .checked_duration_since(Instant::now())
            .filter(|left| !left.is_zero())
            .context("no complete request line within the time allowed")?;
        stream.set_read_timeout(Some(left))?;
        let n = match stream.read(&mut chunk) {
            Ok(n) => n,
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                bail!("no complete request line within the time allowed")
            }
            Err(e) => return Err(e.into()),
        };
        if n == 0 {
            bail!("the request ended without a newline");
        }
        if let Some(line) = line.take(&chunk[..n])? {
            return Ok(line);
        }
    }
}

/// A request line as its reads arrive.
#[derive(Default)]
struct Line {
    bytes: Vec<u8>,
    /// Bytes searched for the newline so far.
    scanned: usize,
}
impl Line {
    /// Adds `chunk`, and returns the line once it has its newline.
    fn take(&mut self, chunk: &[u8]) -> Result<Option<String>> {
        // Only the new bytes are searched: rescanning the whole line on every read would make a
        // long request take time quadratic in its length.
        let end = chunk
            .iter()
            .position(|b| *b == b'\n')
            .map(|at| self.bytes.len() + at);
        self.scanned += end.map_or(chunk.len(), |end| end + 1 - self.bytes.len());
        self.bytes.extend_from_slice(chunk);
        // A read can carry the newline past the limit, so the limit applies to where the
        // line ends, not only to what has been read before it.
        if end.map_or(self.bytes.len(), |end| end + 1) > MAX_REQUEST {
            bail!("the request line is longer than {MAX_REQUEST} bytes");
        }
        let Some(end) = end else {
            return Ok(None);
        };
        let mut bytes = std::mem::take(&mut self.bytes);
        bytes.truncate(end + 1);
        String::from_utf8(bytes)
            .map(Some)
            .context("the request is not UTF-8")
    }
}

fn write_line(stream: &UnixStream, version: u64, value: &Value) -> Result<()> {
    let mut line = protocol::stamp_as(value, version)?.to_string();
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
                    let (next, waited) = self
                        .changed
                        .wait_timeout(latest, IDLE_CHECK)
                        .expect("invariant: no panic holds the lock");
                    latest = next;
                    if waited.timed_out() && hung_up(stream) {
                        self.closed.store(true, Ordering::Relaxed);
                        return;
                    }
                }
            };
            if write_within(stream, line.as_bytes()).is_err() {
                self.closed.store(true, Ordering::Relaxed);
                return;
            }
        }
    }
}

/// Whether a subscriber's client has closed its end. Subscribers only read, so anything it
/// sends is ignored.
fn hung_up(stream: &UnixStream) -> bool {
    use std::os::fd::AsRawFd;
    let mut byte = 0u8;
    // SAFETY: recv writes at most one byte into `byte`, which outlives the call, and the
    // descriptor stays open while `stream` is borrowed. MSG_PEEK leaves the data queued and
    // MSG_DONTWAIT keeps the call from blocking.
    let n = unsafe {
        libc::recv(
            stream.as_raw_fd(),
            (&raw mut byte).cast(),
            1,
            libc::MSG_PEEK | libc::MSG_DONTWAIT,
        )
    };
    match n {
        0 => true,
        n if n > 0 => false,
        _ => !matches!(
            std::io::Error::last_os_error().kind(),
            ErrorKind::WouldBlock | ErrorKind::Interrupted
        ),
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
    /// Adds a subscriber whose first message is `snapshot` of the current revision, unless
    /// `MAX_SUBSCRIBERS` are already open. `snapshot` returns the whole line to send.
    pub fn subscribe(&self, snapshot: impl FnOnce(u64) -> Result<String>) -> Result<Arc<Mailbox>> {
        self.prune();
        if self.subscribers.borrow().len() >= MAX_SUBSCRIBERS {
            bail!(
                "this kitchen already has {MAX_SUBSCRIBERS} live boards open; close one and retry"
            );
        }
        let mailbox = Arc::new(Mailbox::default());
        mailbox.put(snapshot(self.revision.get())?.into());
        self.subscribers.borrow_mut().push(mailbox.clone());
        Ok(mailbox)
    }
    /// The number of saved changes so far, which the next snapshot carries.
    pub fn revision(&self) -> u64 {
        self.revision.get()
    }
    /// Forgets subscribers whose writer has stopped. A writer holds its mailbox for as long as
    /// it runs, so a mailbox only the hub still holds has nobody to deliver it, whatever ended
    /// the writer; a writer that saw its client go also marks it closed.
    pub fn prune(&self) {
        self.subscribers
            .borrow_mut()
            .retain(|s| Arc::strong_count(s) > 1 && !s.closed());
    }
    /// Counts a saved change and gives every live subscriber the snapshot after it. Builds the
    /// snapshot only when someone is listening.
    pub fn publish(&self, snapshot: impl FnOnce(u64) -> Result<String>) -> Result<()> {
        self.prune();
        let subscribers = self.subscribers.borrow();
        let revision = self.revision.get() + 1;
        self.revision.set(revision);
        if subscribers.is_empty() {
            return Ok(());
        }
        let line: Arc<str> = snapshot(revision)?.into();
        for subscriber in subscribers.iter() {
            subscriber.put(line.clone());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(revision: u64) -> Result<String> {
        protocol::stamped_line(&json!({"revision": revision}))
    }

    #[test]
    fn a_request_at_the_size_limit_is_read_in_time_linear_in_its_length() {
        let mut text = vec![b' '; MAX_REQUEST - 1];
        text.push(b'\n');
        let mut line = Line::default();
        // Small reads, as a client in a loaded machine delivers them.
        let mut whole = None;
        for piece in text.chunks(512) {
            whole = line.take(piece).unwrap();
        }
        assert_eq!(whole.unwrap().len(), MAX_REQUEST);
        // Each byte is searched once; rescanning the line on every read would search about
        // a thousand times as many.
        assert_eq!(line.scanned, MAX_REQUEST);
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

    #[test]
    fn subscribers_that_come_and_go_on_a_quiet_kitchen_leave_nothing_behind() {
        let hub = Hub::default();
        for _ in 0..100 {
            // The writer is gone as soon as its handle is dropped, with no publish between.
            drop(hub.subscribe(snapshot).unwrap());
            assert!(hub.subscribers.borrow().len() <= 1);
        }
        hub.prune();
        assert!(hub.subscribers.borrow().is_empty());
        assert_eq!(hub.revision.get(), 0);
    }

    #[test]
    fn subscribers_are_capped_and_a_freed_place_can_be_taken_again() {
        let hub = Hub::default();
        let mut open: Vec<_> = (0..MAX_SUBSCRIBERS)
            .map(|_| hub.subscribe(snapshot).unwrap())
            .collect();
        let Err(error) = hub.subscribe(snapshot) else {
            panic!("a subscriber past the cap was accepted");
        };
        let error = error.to_string();
        assert!(error.contains("16 live boards open"), "{error}");
        open.pop();
        open.push(hub.subscribe(snapshot).unwrap());
        assert_eq!(hub.subscribers.borrow().len(), MAX_SUBSCRIBERS);
    }
}
