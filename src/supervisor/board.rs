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
/// Where a sender's board keeps a request ID it sent to a kitchen that keeps none.
const PEER_SENT: &str = "peer-sent:";
/// The refusal of `--new-ask` on a ticket that stays in this kitchen.
const NEW_ASK_HERE: &str = "Refused: --new-ask titles the ask the receiving kitchen's board creates, so it is only for a ticket to another kitchen's sous. For this kitchen, link the ticket with --ask, creating the ask first with kitchen ask create \"TITLE\" if the board is on.";

impl Supervisor {
    /// Runs `run` once per request ID: a retry with the same ID and payload gets the saved answer.
    /// The change and its receipt are saved together; if `run` or the save fails, state goes back
    /// to what it was, so a retry neither finds a receipt for work that was never saved nor
    /// repeats work that was. Without an ID it just runs and saves.
    pub(super) fn retry_safe(
        &mut self,
        request: &Request,
        key: Option<&str>,
        run: impl FnOnce(&mut Self) -> Result<Value>,
    ) -> Result<Value> {
        self.retry_safe_in("", request, key, run)
    }

    /// `retry_safe` with its receipts kept under `scope`, apart from other requests that use
    /// the same caller-chosen IDs.
    fn retry_safe_in(
        &mut self,
        scope: &str,
        request: &Request,
        key: Option<&str>,
        run: impl FnOnce(&mut Self) -> Result<Value>,
    ) -> Result<Value> {
        let shown = key;
        let key = key.map(|key| format!("{scope}{key}"));
        let key = key.as_deref();
        let payload = receipt_payload(request)?;
        let kept = if scope.is_empty() {
            &self.state.receipts
        } else {
            &self.state.peer_receipts
        };
        if let Some(receipt) = key.and_then(|key| kept.get(key)) {
            if receipt.payload == payload {
                return Ok(receipt.result.clone());
            }
            bail!(
                "Refused: request ID {} was already used for a different request. Use a new --request-id for new work.",
                shown.unwrap_or_default()
            );
        }
        let before = self.state.clone();
        let staged = run(self).and_then(|result| {
            if let Some(key) = key {
                let receipts = if scope.is_empty() {
                    &mut self.state.receipts
                } else {
                    &mut self.state.peer_receipts
                };
                receipts.insert(
                    key.into(),
                    Receipt {
                        payload,
                        result: result.clone(),
                    },
                );
            }
            self.save()?;
            Ok(result)
        });
        if staged.is_err() {
            self.state = before;
        }
        staged
    }

    /// Answers a replay-only ticket from the receipt its request ID left, or refuses it: with
    /// the sender's ask closed, only a ticket this kitchen already queued may be returned.
    pub(super) fn replay(&self, request: &Request, origin: Option<&Path>) -> Result<Value> {
        let Request::Ticket {
            request_id,
            sender_ask,
            ..
        } = request
        else {
            unreachable!("only tickets are replayed")
        };
        if let Some(key) = request_id
            && let Some(receipt) = self.state.receipts.get(key)
            && receipt.payload == receipt_payload(request)?
        {
            let mut answer = receipt.result.clone();
            answer["request_id"] = json!(key);
            return Ok(answer);
        }
        let ask = sender_ask.map_or("its ask".to_string(), |a| format!("ask {a}"));
        let sender = origin
            .and_then(Path::file_name)
            .map(|id| {
                let id = id.to_string_lossy();
                if id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
                {
                    format!(" --kitchen-id {id}")
                } else {
                    format!(" --kitchen-id {}", crate::platform::quote(&id))
                }
            })
            .unwrap_or_default();
        let reopen = sender_ask.map_or(String::new(), |a| {
            format!(" Run kitchen{sender} ask update {a} --reopen, then send again.")
        });
        bail!(
            "Refused: {ask} on the sending board is closed.{reopen} This kitchen queued nothing under this request ID with this text, so the send isn't a retry of an earlier one."
        )
    }

    /// Refuses a write whose IDs were read from another board: one this kitchen had before it
    /// was closed and opened again, where `A3` named some other ask.
    pub(super) fn same_board(&self, request: &Request) -> Result<()> {
        match request.history() {
            Some(history) if history != self.state.board.history => bail!(
                "Refused: the kitchen was closed and opened again since this board loaded, so its IDs now name other items. Nothing changed; reopen the board and try again."
            ),
            _ => Ok(()),
        }
    }

    pub(super) fn board_off(&self) -> anyhow::Error {
        let id = self.home.file_name().unwrap_or_default().to_string_lossy();
        anyhow::anyhow!(
            "Refused: the board is off in this kitchen. To turn it on, put board = true in kitchens/{id}/config.toml in the kitchen state folder, then run kitchen --kitchen-id {id} suspend and kitchen --kitchen-id {id} open --resume."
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
            if origin.is_none() && new_ask.is_some() {
                bail!("{NEW_ASK_HERE}");
            }
            if new_ask.is_some() {
                bail!(
                    "Refused: --new-ask titles the ask the receiving kitchen's board creates, and this kitchen's board is off. Nothing was queued; send without --new-ask."
                );
            }
            return Ok(None);
        }
        if let Some(origin) = origin {
            if let Some(reply) = reply_to {
                return match self.state.reply_ask(reply, origin) {
                    Some(ask) => Ok(Some(ask)),
                    None => {
                        let id = self.home.file_name().unwrap_or_default().to_string_lossy();
                        bail!(
                            "Refused: this kitchen has no record of sending ticket {reply} to yours, so this can't be its answer. If it is new work, send it without --reply-to: kitchen ticket sous --kitchen-id {} \"TEXT\", adding --ask ID if your kitchen keeps a board.",
                            crate::platform::quote(&id)
                        )
                    }
                };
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
            bail!("{NEW_ASK_HERE}");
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
            match request {
                Request::PeerTicket { ask: None, .. } => return Ok(json!({"board": false})),
                Request::PeerTicket { ask: Some(_), .. } => bail!("{}", crate::BOARD_OFF_ASK),
                _ => {}
            }
            return Err(self.board_off());
        }
        self.same_board(request)?;
        match request {
            Request::PeerTicket {
                kitchen,
                instance,
                ask,
                reply,
                ticket,
                request_id,
                answer_to,
            } => match (ask, ticket) {
                // A request ID here is one the receiving kitchen didn't keep, so this board
                // remembers it was used and refuses a resend that would queue the work again.
                (Some(ask), Some(ticket)) => self.retry_safe(request, None, |s| {
                    let elsewhere = s.state.sent_peer_ticket(*ask, ticket, kitchen, instance)?;
                    if let Some(key) = request_id {
                        s.state.peer_receipts.insert(
                            format!("{PEER_SENT}{key}"),
                            Receipt {
                                payload: Value::Null,
                                result: json!({"ticket": ticket, "kitchen": kitchen}),
                            },
                        );
                    }
                    Ok(match elsewhere {
                        Some(linked) => {
                            json!({"board": true, "ask": linked, "linked_elsewhere": true})
                        }
                        None => json!({"board": true, "ask": ask}),
                    })
                }),
                // The ID names the ticket queued in the other kitchen, so its check is kept apart
                // from requests to this one.
                // A fresh check needs an open ask; one that passes from its receipt while the ask
                // is closed only lets the send be replayed, never queue new work.
                (Some(ask), None) => {
                    if let Some(sent) = request_id
                        .as_deref()
                        .and_then(|key| self.state.peer_receipts.get(&format!("{PEER_SENT}{key}")))
                    {
                        bail!(
                            "Refused: request ID {} already sent ticket {} to {}, which keeps no request IDs, so sending it again would queue a second ticket. Nothing was sent.",
                            request_id.as_deref().unwrap_or_default(),
                            sent.result["ticket"].as_str().unwrap_or_default(),
                            sent.result["kitchen"].as_str().unwrap_or_default(),
                        );
                    }
                    self.retry_safe_in("peer-ticket:", request, request_id.as_deref(), |s| {
                        s.state.board.open_ask(*ask)?;
                        Ok(json!({"board": true}))
                    })?;
                    let open = self.state.board.open_ask(*ask).is_ok();
                    Ok(json!({"board": true, "replay_only": !open}))
                }
                (None, Some(ticket)) if *reply => self.retry_safe(request, None, |s| {
                    if let Some(original) = answer_to {
                        s.state.sent_answer(original, ticket, kitchen);
                    }
                    Ok(json!({"board": true}))
                }),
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
                        "Refused: nothing to change. Pass --title, --parent, --root, --rank, --done, --reopen, --drop, --explainer or --no-explainer."
                    );
                }
                self.retry_safe(request, None, |s| {
                    s.state.update_ask(*ask, changes)?;
                    Ok(json!({"ask": s.state.ask_view(*ask)?}))
                })
            }
            Request::AskRefreshExplainer { ask, by, .. } => {
                match by {
                    Caller::HeadChef => {}
                    Caller::Sous => bail!(
                        "Refused: refreshing an explainer is the head chef's request to the sous. Refresh it yourself and attach it with kitchen ask update {ask} --explainer LINK."
                    ),
                    Caller::Agent(name) => bail!(
                        "Refused: {name} is not this kitchen's sous, so it can't ask for an explainer refresh. If ask {ask}'s explainer needs one, say so in your report."
                    ),
                }
                self.retry_safe(request, None, |s| {
                    let ticket = s.state.refresh_explainer(*ask)?;
                    Ok(json!({"ask": ask, "ticket": ticket}))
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
                ..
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
                ..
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
            Request::Snapshot => Ok(serde_json::to_value(
                self.state.snapshot(self.hub.revision(), &self.liveness)?,
            )?),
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

/// What a request's receipt compares: the request without its ID, or whether it may only be
/// replayed, so a replay matches the send that left the receipt.
fn receipt_payload(request: &Request) -> Result<Value> {
    let mut payload = serde_json::to_value(request)?;
    if let Some(fields) = payload.as_object_mut() {
        fields.remove("request_id");
        fields.remove("replay_only");
    }
    Ok(payload)
}
