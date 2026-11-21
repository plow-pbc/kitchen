//! Jumping from the board to an agent's own screen, and back.
//!
//! The supervisor's host gives the command that shows the agent through a viewer of the
//! board's own, so other people watching the kitchen keep what they see. Inline, the board
//! hands its terminal to that viewer and takes it back when the viewer detaches. With a Rex
//! session, the viewer opens in a split of that session and the board keeps running beside it.

use super::model::Model;
use crate::board::AskId;
use anyhow::{Context, Result, bail};
use std::{path::PathBuf, process::Command};

/// Where to jump.
pub enum Target {
    /// The named agent.
    Agent(String),
    /// The sous, with an ask's tag typed in its input when that is safe.
    Sous(Option<AskId>),
}

/// What a jump needs from the shell.
pub enum Jumped {
    /// Run this command in the board's own terminal, then come back.
    Inline(Vec<String>),
    /// The viewer opened elsewhere; say this.
    Elsewhere(String),
}

pub struct Jumper {
    pub home: PathBuf,
    /// The Rex session that jumps open a split in.
    pub rex: Option<String>,
    /// Jumps so far, so each viewer gets a name of its own.
    count: u32,
}

impl Jumper {
    pub fn new(home: PathBuf, rex: Option<String>) -> Jumper {
        Jumper {
            home,
            rex,
            count: 0,
        }
    }

    /// Asks for the viewer and opens it, and says whether the prefix was typed.
    pub fn jump(&mut self, target: Target) -> Result<(Jumped, Option<String>)> {
        let (name, prefix) = match target {
            Target::Agent(name) => (name, None),
            Target::Sous(ask) => ("sous".to_owned(), ask.map(|a| format!("[{a}] "))),
        };
        self.count += 1;
        let viewer = format!("board-{}-{}", std::process::id(), self.count);
        let (command, typed) = super::client::jump(&self.home, &name, &viewer, prefix.clone())?;
        let said = prefix.map(|p| {
            let p = p.trim();
            if typed {
                format!("Typed {p} in the sous's input; it is not sent")
            } else {
                format!("The sous wasn't at an empty prompt; start your message with {p}")
            }
        });
        let Some(session) = &self.rex else {
            return Ok((Jumped::Inline(command), said));
        };
        let out = Command::new("rex")
            .args([
                "split",
                "-s",
                session,
                "--shell=none",
                "--label",
                &name,
                "--",
            ])
            .args(&command)
            .output()
            .context("could not run rex split")?;
        if !out.status.success() {
            bail!("rex split: {}", String::from_utf8_lossy(&out.stderr).trim());
        }
        let opened = format!("{name} opened in a split of Rex session {session}");
        Ok((Jumped::Elsewhere(opened), said))
    }
}

/// The agent a cook jump from `item` shows, or why there is none.
pub fn agent_for(model: &Model, item: &super::Item) -> Result<String> {
    match model.cook_of(item) {
        Some(cook) => Ok(cook.to_owned()),
        None => bail!("no cook works on this row; pick a ticket, a report or a blocked cook"),
    }
}
