//! Board requests in the supervisor: who may make each one, how a ticket finds its ask, and the
//! receipts that make a retried request return its first answer. The records and their rules
//! live in `crate::board`; this module only checks the caller and the setting, then calls them.

use super::Supervisor;
use crate::{
    board::{AskId, Author, Source, Via},
    protocol::{Caller, Request},
    state::Receipt,
};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::path::Path;

/// The longest title kitchen takes from a peer ticket's first line.
const TITLE_LIMIT: usize = 80;

impl Supervisor {
    /// Runs `run` once per request ID: a retry with the same ID and payload gets the saved answer,
    /// and the receipt is saved with the change. Without an ID it just runs and saves.
    pub(super) fn retry_safe(
        &mut self,
        request: &Request,
        key: Option<&str>,
        run: impl FnOnce(&mut Self) -> Result<Value>,
    ) -> Result<Value> {
        let Some(key) = key else {
            let result = run(self)?;
            self.save()?;
            return Ok(result);
        };
        let mut payload = serde_json::to_value(request)?;
        if let Some(fields) = payload.as_object_mut() {
            fields.remove("request_id");
        }
        if let Some(receipt) = self.state.receipts.get(key) {
            if receipt.payload == payload {
                return Ok(receipt.result.clone());
            }
            bail!(
                "Refused: request ID {key} was already used for a different request. Use a new --request-id for new work."
            );
        }
        let result = run(self)?;
        self.state.receipts.insert(
            key.into(),
            Receipt {
                payload,
                result: result.clone(),
            },
        );
        self.save()?;
        Ok(result)
    }

    pub(super) fn board_off(&self) -> anyhow::Error {
        let files = crate::settings::files_for_kitchen(&self.home)
            .map(|[global, project]| format!("{} or {}", global.display(), project.display()))
            .unwrap_or_else(|_| "the kitchen's config.toml".into());
        anyhow::anyhow!(
            "The board is off in this kitchen. To turn it on, put board = true in {files}, then restart the kitchen with kitchen suspend and kitchen open --resume."
        )
    }

    /// The ask a new ticket serves, created first for a new peer ticket. With the board on, a
    /// ticket of this kitchen's own that names no ask is refused here, before it is queued.
    pub(super) fn ticket_ask(
        &mut self,
        text: &str,
        origin: Option<&Path>,
        reply_to: Option<&str>,
        ask: Option<AskId>,
        new_ask: Option<&str>,
    ) -> Result<Option<AskId>> {
        if !self.state.board.on {
            if ask.is_some() {
                return Err(self.board_off());
            }
            // A peer may title an ask for a receiving board; without one there is nothing to title.
            return Ok(None);
        }
        if let Some(origin) = origin {
            if let Some(reply) = reply_to {
                return Ok(self.state.reply_ask(reply));
            }
            let kitchen = crate::project::read(origin)
                .map(|p| p.name)
                .unwrap_or_else(|_| origin.display().to_string());
            let first = text.lines().find(|l| !l.trim().is_empty()).unwrap_or(text);
            let title: String = new_ask.unwrap_or(first).chars().take(TITLE_LIMIT).collect();
            return self
                .state
                .create_ask(&title, None, None, Source::Kitchen(kitchen))
                .map(Some);
        }
        if new_ask.is_some() {
            bail!(
                "Refused: --new-ask titles the ask another kitchen creates for your ticket. For this kitchen, run kitchen ask create \"TITLE\" and pass --ask with the new ID."
            );
        }
        match ask {
            Some(id) => self.state.board.open_ask(id).map(|a| Some(a.id)),
            None => bail!(
                "Refused: this kitchen keeps a board, so every ticket names the ask it serves. Open asks: {}. Add --ask ID, or first run kitchen ask create \"TITLE\" [--parent ID] and use the ID it returns.",
                self.state.board.open_list()
            ),
        }
    }

    /// Answers every board request except `Ticket`, which the supervisor handles beside tickets.
    pub(super) fn board_request(&mut self, request: &Request) -> Result<Value> {
        if !self.state.board.on {
            // A peer sender with its board off sends exactly as before.
            if let Request::PeerTicket { ask: None, .. } = request {
                return Ok(json!({"board": false}));
            }
            return Err(self.board_off());
        }
        match request {
            Request::PeerTicket {
                kitchen,
                ask,
                reply,
                ticket,
            } => match (ask, ticket) {
                (Some(ask), Some(ticket)) => self.retry_safe(request, None, |s| {
                    s.state.sent_peer_ticket(*ask, ticket, kitchen)?;
                    Ok(json!({"board": true, "ask": ask}))
                }),
                (Some(ask), None) => {
                    self.state.board.open_ask(*ask)?;
                    Ok(json!({"board": true}))
                }
                (None, _) if *reply => Ok(json!({"board": true})),
                (None, _) => bail!(
                    "Refused: this kitchen keeps a board, so a ticket to another kitchen names the ask it serves here. Open asks: {}. Add --ask ID, or first run kitchen ask create \"TITLE\". --new-ask TITLE names the ask the other kitchen creates.",
                    self.state.board.open_list()
                ),
            },
            Request::TicketRelink { ticket, ask, by } => {
                sous_only(by)?;
                self.retry_safe(request, None, |s| {
                    let ticket = s.state.relink_ticket(ticket, *ask)?;
                    Ok(json!({"ticket": ticket, "ask": ask}))
                })
            }
            Request::AskCreate {
                title,
                parent,
                rank,
                request_id,
                by,
            } => {
                sous_only(by)?;
                self.retry_safe(request, request_id.as_deref(), |s| {
                    let id = s
                        .state
                        .create_ask(title, *parent, *rank, Source::HeadChef)?;
                    Ok(json!({"ask": s.state.ask_view(id)?}))
                })
            }
            Request::AskUpdate { ask, changes, by } => {
                sous_only(by)?;
                if changes == &Default::default() {
                    bail!(
                        "Refused: nothing to change. Pass --title, --parent, --root, --rank, --done, --reopen or --drop."
                    );
                }
                self.retry_safe(request, None, |s| {
                    s.state.update_ask(*ask, changes)?;
                    Ok(json!({"ask": s.state.ask_view(*ask)?}))
                })
            }
            Request::AskList { state } => Ok(json!({"asks": self.state.ask_views(*state)?})),
            Request::AskThread { ask } => Ok(json!({
                "ask": self.state.ask_view(*ask)?,
                "entries": self.state.thread(*ask)?,
            })),
            Request::AskMessage {
                ask,
                text,
                request_id,
                by,
            } => {
                let from = match by {
                    Caller::HeadChef => Author::HeadChef,
                    Caller::Sous => Author::Sous,
                    Caller::Agent(name) => return Err(cook_refused(name)),
                };
                self.retry_safe(request, request_id.as_deref(), |s| {
                    let ticket = s.state.post(*ask, from, text)?;
                    Ok(json!({"ask": ask, "ticket": ticket}))
                })
            }
            Request::QuestionFile {
                ask,
                text,
                options,
                recommend,
                request_id,
                by,
            } => {
                sous_only(by)?;
                self.retry_safe(request, request_id.as_deref(), |s| {
                    let id = s
                        .state
                        .file_question(*ask, text, options.clone(), *recommend)?;
                    Ok(json!({"question": s.state.board.question(id)?}))
                })
            }
            Request::QuestionAnswer {
                question,
                reply,
                by,
            } => {
                let via = match by {
                    Caller::HeadChef => Via::Board,
                    Caller::Sous => Via::Chat,
                    Caller::Agent(name) => return Err(cook_refused(name)),
                };
                self.retry_safe(request, None, |s| {
                    let ticket = s.state.answer_question(*question, reply, via)?;
                    Ok(json!({"question": s.state.board.question(*question)?, "ticket": ticket}))
                })
            }
            Request::QuestionWithdraw {
                question,
                reason,
                by,
            } => {
                sous_only(by)?;
                self.retry_safe(request, None, |s| {
                    s.state.withdraw_question(*question, reason.as_deref())?;
                    Ok(json!({"question": s.state.board.question(*question)?}))
                })
            }
            Request::QuestionList { ask, state } => Ok(json!({
                "questions": self.state.question_views(*ask, *state)?,
            })),
            _ => unreachable!("board_request called with a non-board request"),
        }
    }
}

fn cook_refused(name: &str) -> anyhow::Error {
    anyhow::anyhow!(
        "Refused: {name} is not this kitchen's sous, so it can read the board but not change it. Read it with kitchen ask list and kitchen ask thread ID, and put what you found in your report."
    )
}

/// Ask and question records are the sous's to keep.
fn sous_only(by: &Caller) -> Result<()> {
    match by {
        Caller::Sous => Ok(()),
        Caller::Agent(name) => Err(cook_refused(name)),
        Caller::HeadChef => bail!(
            "Refused: the sous keeps the asks and questions. From your shell, answer with kitchen question answer ID --choice N, or tell the sous with kitchen ask message ID \"TEXT\"."
        ),
    }
}
