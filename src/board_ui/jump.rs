//! Jumping from the board to an agent's own screen, and back.
//!
//! The supervisor's host gives the command that shows the agent through a viewer of the
//! board's own, so other people watching the kitchen keep what they see. Inline, the board
//! hands its terminal to that viewer and takes it back when the viewer detaches. With a Rex
//! session, the viewer opens in a split of that session and the board keeps running beside it.

use super::{client, model::Model};
use crate::{board::AskId, protocol::Caller};
use anyhow::{Result, bail};
use std::path::PathBuf;

/// Where to jump.
pub enum Target {
    /// The named agent.
    Agent(String),
    /// The sous, with an ask's tag typed in its input when that is safe.
    Sous(Option<Tag>),
}

/// An ask whose tag the head chef wants typed, and the board history its ID was read from.
#[derive(Clone)]
pub struct Tag {
    pub ask: AskId,
    pub history: String,
}

/// What a jump needs from the shell.
pub enum Jumped {
    /// Run `command` in the board's own terminal until it exits, then end `viewer`. With
    /// `ask`, ask for its tag once the viewer shows the sous.
    Inline {
        command: Vec<String>,
        viewer: String,
        ask: Option<Tag>,
    },
    /// The agent is in front elsewhere; say this.
    Elsewhere(String),
}

pub struct Jumper {
    home: PathBuf,
    by: Caller,
    /// The Rex session that jumps open a split in.
    rex: Option<String>,
}

impl Jumper {
    pub fn new(home: PathBuf, by: Caller, rex: Option<String>) -> Jumper {
        Jumper { home, by, rex }
    }

    /// Asks for the viewer and opens it, or says where the agent came to the front.
    pub fn jump(&self, target: Target) -> Result<Jumped> {
        let (name, ask) = match target {
            Target::Agent(name) => (name, None),
            Target::Sous(ask) => ("sous".to_owned(), ask),
        };
        // A fresh name for every jump, so no viewer is ever taken for another.
        let id = uuid::Uuid::new_v4().simple().to_string();
        let viewer = format!("board-{}", &id[..12]);
        let Some(command) = client::jump(&self.home, &name, &viewer)? else {
            // The sous's own Rex tab is in front now, so its tag can be asked for at once.
            let said = match ask {
                Some(tag) => tagged(tag.ask, client::tag_sous(&self.home, &self.by, &tag, None)),
                None => format!("{name}'s own Rex tab is in front"),
            };
            return Ok(Jumped::Elsewhere(said));
        };
        let Some(session) = &self.rex else {
            return Ok(Jumped::Inline {
                command,
                viewer,
                ask,
            });
        };
        if let Err(error) = crate::rex::split(session, &name, &command) {
            let _ = client::end_view(&self.home, &viewer);
            return Err(error);
        }
        Ok(Jumped::Elsewhere(match ask {
            Some(tag) => tagged(
                tag.ask,
                client::tag_when_viewing(&self.home, &self.by, &tag, &viewer),
            ),
            None => format!("{name} opened in a split of Rex session {session}"),
        }))
    }
}

/// What the head chef needs to know about the tag he asked for.
pub fn tagged(ask: AskId, result: Result<Option<bool>>) -> String {
    match result {
        Ok(Some(true)) => format!("Typed [{ask}] in the sous's input; it is not sent"),
        Ok(_) => format!("Start your message to the sous with [{ask}]; nothing was typed"),
        Err(error) => format!("Start your message with [{ask}]; nothing was typed: {error:#}"),
    }
}

/// The agent a cook jump from `item` shows, or why there is none.
pub fn agent_for(model: &Model, item: &super::Item) -> Result<String> {
    match model.cook_of(item) {
        Some(cook) => Ok(cook.to_owned()),
        None => bail!("no cook works on this row; pick a ticket, a report or a blocked cook"),
    }
}
