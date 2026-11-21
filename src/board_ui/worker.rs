//! The board's requests to its supervisor, run on one worker thread so a slow or stuck
//! supervisor never freezes the screen. The shell hands over a job and keeps drawing; the
//! result comes back on the next turn of its loop. The queue is short, and a full one is refused
//! at once rather than letting presses pile up behind a supervisor that is not answering.

use super::{
    client,
    jump::{Jumped, Jumper, Target},
};
use crate::{
    board::{AskId, QuestionId, Reply},
    protocol::Caller,
};
use anyhow::Result;
use std::{
    path::PathBuf,
    sync::mpsc::{self, Receiver, SyncSender, TrySendError},
    thread,
};

/// Jobs waiting beyond the one running.
const QUEUE: usize = 4;

pub enum Job {
    /// `op` names the panel's request, so its result finds the panel that sent it.
    Answer {
        op: u64,
        question: QuestionId,
        reply: Reply,
    },
    /// `request_id` stays the same when the head chef retries, so a retry after a lost answer
    /// can't post the message twice.
    Message {
        op: u64,
        ask: AskId,
        text: String,
        request_id: String,
    },
    Jump(Target),
    /// Ends a viewer the board opened.
    EndView(String),
    /// Opens an explainer page in the browser.
    OpenExplainer(String),
    /// Asks the sous, as a head-chef message, to refresh ask `ask`'s explainer.
    RefreshExplainer(AskId),
    /// The full text of report `report`, for ticket `ticket`'s text screen.
    Report {
        ticket: String,
        report: String,
    },
}

pub enum Done {
    Answered(u64, QuestionId, Result<()>),
    Messaged(u64, AskId, Result<()>),
    Jumped(Result<Jumped>),
    Ended(Result<()>),
    Opened(Result<()>),
    Refreshed(AskId, Result<()>),
    Report { ticket: String, text: String },
}

pub struct Worker {
    jobs: SyncSender<Job>,
    done: Receiver<Done>,
}

impl Worker {
    pub fn start(home: PathBuf, by: Caller, rex: Option<String>) -> Worker {
        let (jobs, queue) = mpsc::sync_channel::<Job>(QUEUE);
        let (finished, done) = mpsc::channel();
        thread::spawn(move || {
            let jumper = Jumper::new(home.clone(), by.clone(), rex);
            for job in queue {
                let result = match job {
                    Job::Answer {
                        op,
                        question,
                        reply,
                    } => Done::Answered(op, question, client::answer(&home, &by, question, reply)),
                    Job::Message {
                        op,
                        ask,
                        text,
                        request_id,
                    } => {
                        let sent = client::message(&home, &by, ask, text, request_id);
                        Done::Messaged(op, ask, sent)
                    }
                    Job::Jump(target) => Done::Jumped(jumper.jump(target)),
                    Job::EndView(viewer) => Done::Ended(client::end_view(&home, &viewer)),
                    Job::OpenExplainer(link) => Done::Opened(crate::platform::open_page(&link)),
                    Job::RefreshExplainer(ask) => {
                        Done::Refreshed(ask, client::refresh_explainer(&home, &by, ask))
                    }
                    Job::Report { ticket, report } => Done::Report {
                        ticket,
                        text: client::report_text(&home, &report)
                            .unwrap_or_else(|error| format!("{error:#}")),
                    },
                };
                if finished.send(result).is_err() {
                    return;
                }
            }
        });
        Worker { jobs, done }
    }

    /// Queues `job`, or says why it can't be.
    pub fn send(&self, job: Job) -> Result<(), &'static str> {
        self.jobs.try_send(job).map_err(|error| match error {
            TrySendError::Full(_) => "the kitchen is still answering earlier requests; try again",
            TrySendError::Disconnected(_) => "the board's request worker stopped",
        })
    }

    /// Results that have come back since the last call.
    pub fn done(&self) -> Vec<Done> {
        self.done.try_iter().collect()
    }
}
