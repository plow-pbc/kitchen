//! The board's key reader. A thread of its own reads the terminal, so the board's loop never
//! waits inside the terminal library: once its terminal has closed, that library can read it
//! forever without returning. The loop watches for the hang-up itself, and the board ends
//! without the reader, which goes when the process does.

use crate::platform::KeyInput;
use anyhow::Result;
use ratatui::crossterm::event::{self, Event};
use std::{
    io,
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    thread,
    time::Duration,
};

/// How long the reader waits for an event before it looks for a pause.
const READ: Duration = Duration::from_millis(20);
/// How long a pause waits for the reader to stop reading.
const STOP: Duration = Duration::from_secs(1);

/// Where the reader's events come from: the terminal library, or a stand-in in tests.
trait Source {
    fn poll(&mut self, wait: Duration) -> io::Result<bool>;
    fn read(&mut self) -> io::Result<Event>;
}

struct Terminal;
impl Source for Terminal {
    fn poll(&mut self, wait: Duration) -> io::Result<bool> {
        event::poll(wait)
    }
    fn read(&mut self) -> io::Result<Event> {
        event::read()
    }
}

/// The board's pause requests and the reader's answers. Each request has a number, and the
/// reader answers a request only after emptying the source of buffered events for that very
/// request: one that comes while it answers an earlier one is emptied for again.
#[derive(Default)]
struct Handoff {
    state: Mutex<Pauses>,
    changed: Condvar,
}

#[derive(Default)]
struct Pauses {
    /// The newest pause asked for.
    asked: u64,
    /// The newest pause the reader emptied the source for, and so stopped for.
    stopped: u64,
    /// Whether the board wants the reader stopped.
    held: bool,
}

impl Handoff {
    fn lock(&self) -> MutexGuard<'_, Pauses> {
        self.state
            .lock()
            .expect("invariant: no panic holds the pause lock")
    }

    /// Asks the reader to stop and waits up to `wait` for it; false when it did not stop in
    /// time, and then the reader is not held.
    fn pause(&self, wait: Duration) -> bool {
        let mut pauses = self.lock();
        pauses.asked += 1;
        pauses.held = true;
        let asked = pauses.asked;
        self.changed.notify_all();
        let (mut pauses, _) = self
            .changed
            .wait_timeout_while(pauses, wait, |p| p.stopped < asked)
            .expect("invariant: no panic holds the pause lock");
        if pauses.stopped >= asked {
            return true;
        }
        pauses.held = false;
        false
    }

    fn resume(&self) {
        self.lock().held = false;
        self.changed.notify_all();
    }

    /// The reader's side, between reads: for each pause asked, empties `source` of what it
    /// holds, answers that pause, and waits while the board holds the reader.
    fn between_reads(&self, source: &mut impl Source) {
        loop {
            let asked = {
                let pauses = self.lock();
                if pauses.asked == pauses.stopped {
                    return;
                }
                pauses.asked
            };
            // Emptied without the lock, so a closed terminal stuck here holds up no one.
            while let Ok(true) = source.poll(Duration::ZERO) {
                if source.read().is_err() {
                    break;
                }
            }
            let mut pauses = self.lock();
            pauses.stopped = asked;
            self.changed.notify_all();
            // A pause asked meanwhile ends this wait and is emptied for on the next turn.
            while pauses.held && pauses.stopped == pauses.asked {
                pauses = self
                    .changed
                    .wait(pauses)
                    .expect("invariant: no panic holds the pause lock");
            }
        }
    }
}

pub struct Keys {
    events: Receiver<Option<Event>>,
    handoff: Arc<Handoff>,
    terminal: KeyInput,
}

impl Keys {
    pub fn start() -> Result<Keys> {
        let terminal = KeyInput::open()?;
        let (sent, events) = mpsc::channel();
        let handoff = Arc::new(Handoff::default());
        let shared = handoff.clone();
        thread::spawn(move || read(&mut Terminal, &sent, &shared));
        Ok(Keys {
            events,
            handoff,
            terminal,
        })
    }

    /// The events that arrive within `wait`, every one already waiting included; none once the
    /// terminal has gone.
    pub fn next(&self, wait: Duration) -> Option<Vec<Event>> {
        if self.terminal.hung_up() {
            return None;
        }
        let mut events = match self.events.recv_timeout(wait) {
            Ok(Some(event)) => vec![event],
            Ok(None) | Err(RecvTimeoutError::Disconnected) => return None,
            Err(RecvTimeoutError::Timeout) => return Some(Vec::new()),
        };
        while let Ok(event) = self.events.try_recv() {
            events.push(event?);
        }
        Some(events)
    }

    /// Stops reading until `resume`, so another program can have the terminal, and throws away
    /// every key not yet acted on: keys typed as the terminal changes hands are meant for the
    /// other program, never the board. False when the reader did not stop in time, and so may
    /// still be reading.
    pub fn pause(&self) -> bool {
        if !self.handoff.pause(STOP) {
            return false;
        }
        self.discard();
        true
    }

    /// Reads again, after throwing away what was typed while the other program had the terminal
    /// and it did not read.
    pub fn resume(&self) {
        self.discard();
        self.handoff.resume();
    }

    /// Throws away the keys the reader has passed on and those still typed in the terminal.
    fn discard(&self) {
        while let Ok(Some(_)) = self.events.try_recv() {}
        self.terminal.discard_typed();
    }
}

/// Reads events from `source` into `sent` until the board goes or the source fails, stopping
/// whenever the board asks. An end is sent as `None`.
fn read(source: &mut impl Source, sent: &Sender<Option<Event>>, handoff: &Handoff) {
    loop {
        handoff.between_reads(source);
        let event = match source.poll(READ) {
            Ok(false) => continue,
            Ok(true) => source.read().ok(),
            Err(_) => None,
        };
        let end = event.is_none();
        if sent.send(event).is_err() || end {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::crossterm::event::{KeyCode, KeyEvent};
    use std::collections::VecDeque;

    type Hook = Box<dyn FnMut() + Send>;

    /// A source of events the reader has not taken yet. Each hook runs once, the first time a
    /// poll of its kind finds nothing, after the poll has settled on that answer: whatever the
    /// hook does lands just after the reader looked.
    struct Fake {
        held: Arc<Mutex<VecDeque<Event>>>,
        /// For a poll that waits, as between keys.
        on_wait: Option<Hook>,
        /// For a poll that does not, as when emptying for a pause.
        on_empty: Option<Hook>,
    }
    impl Source for Fake {
        fn poll(&mut self, wait: Duration) -> io::Result<bool> {
            let ready = !self.held.lock().unwrap().is_empty();
            if !ready {
                let hook = if wait.is_zero() {
                    self.on_empty.take()
                } else {
                    self.on_wait.take()
                };
                match hook {
                    Some(mut hook) => hook(),
                    None if !wait.is_zero() => thread::sleep(Duration::from_millis(1)),
                    None => {}
                }
            }
            Ok(ready)
        }
        fn read(&mut self) -> io::Result<Event> {
            Ok(self.held.lock().unwrap().pop_front().unwrap())
        }
    }

    fn key(c: char) -> Event {
        Event::Key(KeyEvent::from(KeyCode::Char(c)))
    }

    /// A hook that puts `c` among the held events and has the board ask for a pause, sending
    /// whether it was answered.
    fn key_then_pause(
        c: char,
        held: &Arc<Mutex<VecDeque<Event>>>,
        handoff: &Arc<Handoff>,
        answered: Sender<bool>,
    ) -> Hook {
        let (held, handoff) = (held.clone(), handoff.clone());
        Box::new(move || {
            held.lock().unwrap().push_back(key(c));
            let (handoff, answered) = (handoff.clone(), answered.clone());
            thread::spawn(move || answered.send(handoff.pause(STOP)).unwrap());
            // The request is in before this poll returns.
            thread::sleep(Duration::from_millis(50));
        })
    }

    fn start(fake: Fake, handoff: &Arc<Handoff>) -> Receiver<Option<Event>> {
        let (sent, events) = mpsc::channel();
        let handoff = handoff.clone();
        thread::spawn(move || {
            let mut fake = fake;
            read(&mut fake, &sent, &handoff);
        });
        events
    }

    #[test]
    fn a_pause_asked_just_after_the_reader_looked_waits_for_its_keys_to_go() {
        let handoff = Arc::new(Handoff::default());
        let held = Arc::new(Mutex::new(VecDeque::new()));
        let (answered, answer) = mpsc::channel();
        let fake = Fake {
            held: held.clone(),
            on_wait: Some(key_then_pause('q', &held, &handoff, answered)),
            on_empty: None,
        };
        let events = start(fake, &handoff);
        assert!(answer.recv().unwrap());
        assert!(held.lock().unwrap().is_empty(), "paused with a key held");
        assert!(events.try_recv().is_err(), "the held key was passed on");
    }

    #[test]
    fn a_pause_asked_while_an_earlier_one_is_answered_is_emptied_for_again() {
        let handoff = Arc::new(Handoff::default());
        let held = Arc::new(Mutex::new(VecDeque::from([key('a')])));
        let (answered, answer) = mpsc::channel();
        let fake = Fake {
            held: held.clone(),
            on_wait: None,
            // Once the first emptying finds nothing more, and before it is answered.
            on_empty: Some(key_then_pause('q', &held, &handoff, answered)),
        };
        // The first pause is asked before the reader starts, so it never reads `a` as a key.
        let first = {
            let handoff = handoff.clone();
            thread::spawn(move || handoff.pause(STOP))
        };
        while handoff.lock().asked == 0 {
            thread::yield_now();
        }
        let events = start(fake, &handoff);
        assert!(first.join().unwrap(), "the first pause");
        assert!(answer.recv().unwrap(), "the second pause");
        assert!(held.lock().unwrap().is_empty(), "paused with a key held");
        assert!(events.try_recv().is_err(), "a held key was passed on");
    }

    #[test]
    fn a_paused_reader_reads_nothing_until_it_resumes() {
        let handoff = Arc::new(Handoff::default());
        let held = Arc::new(Mutex::new(VecDeque::new()));
        let fake = Fake {
            held: held.clone(),
            on_wait: None,
            on_empty: None,
        };
        let events = start(fake, &handoff);
        assert!(handoff.pause(STOP));
        held.lock().unwrap().push_back(key('j'));
        thread::sleep(Duration::from_millis(50));
        assert!(events.try_recv().is_err(), "a paused reader read a key");
        handoff.resume();
        let got = events.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(got, Some(key('j')));
    }
}
