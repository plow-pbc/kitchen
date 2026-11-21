//! The board's key reader. A thread of its own reads the terminal, so the board's loop never
//! waits inside the terminal library: once its terminal has closed, that library can read it
//! forever without returning. The loop watches for the hang-up itself, and the board ends
//! without the reader, which goes when the process does.

use crate::platform::KeyInput;
use anyhow::Result;
use ratatui::crossterm::event::{self, Event};
use std::{
    sync::{
        Arc, Condvar, Mutex,
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    thread,
    time::Duration,
};

/// How long the reader waits for an event before it looks for a pause.
const READ: Duration = Duration::from_millis(20);
/// How long a pause waits for the reader to stop reading.
const STOP: Duration = Duration::from_secs(1);

/// What the reader is doing; the board sets `Pause`, the reader answers `Paused`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reading {
    On,
    Pause,
    Paused,
}

type Shared = Arc<(Mutex<Reading>, Condvar)>;

pub struct Keys {
    events: Receiver<Option<Event>>,
    reading: Shared,
    terminal: KeyInput,
}

impl Keys {
    pub fn start() -> Result<Keys> {
        let terminal = KeyInput::open()?;
        let (sent, events) = mpsc::channel();
        let reading: Shared = Arc::new((Mutex::new(Reading::On), Condvar::new()));
        let shared = reading.clone();
        thread::spawn(move || read(&sent, &shared));
        Ok(Keys {
            events,
            reading,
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

    /// Stops reading until `resume`, so another program can have the terminal. False when the
    /// reader did not stop in time, and so may still be reading.
    pub fn pause(&self) -> bool {
        let (lock, changed) = &*self.reading;
        let mut reading = lock
            .lock()
            .expect("invariant: no panic holds the reading lock");
        *reading = Reading::Pause;
        changed.notify_all();
        let (mut reading, _) = changed
            .wait_timeout_while(reading, STOP, |r| *r == Reading::Pause)
            .expect("invariant: no panic holds the reading lock");
        if *reading == Reading::Paused {
            return true;
        }
        *reading = Reading::On;
        false
    }

    pub fn resume(&self) {
        let (lock, changed) = &*self.reading;
        *lock
            .lock()
            .expect("invariant: no panic holds the reading lock") = Reading::On;
        changed.notify_all();
    }
}

/// Reads events into `sent` until the board goes or the terminal fails, stopping whenever the
/// board asks. An end is sent as `None`.
fn read(sent: &Sender<Option<Event>>, reading: &Shared) {
    let (lock, changed) = &**reading;
    loop {
        {
            let mut state = lock
                .lock()
                .expect("invariant: no panic holds the reading lock");
            if *state == Reading::Pause {
                *state = Reading::Paused;
                changed.notify_all();
            }
            while *state == Reading::Paused {
                state = changed
                    .wait(state)
                    .expect("invariant: no panic holds the reading lock");
            }
        }
        let event = match event::poll(READ) {
            Ok(false) => continue,
            Ok(true) => event::read().ok(),
            Err(_) => None,
        };
        let end = event.is_none();
        if sent.send(event).is_err() || end {
            return;
        }
    }
}
