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

/// How long the board shows why nothing will be typed before the sous's tab comes forward.
const READ_FIRST: std::time::Duration = std::time::Duration::from_millis(1500);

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
    /// `note` shows a line on the board at once, before the jump moves the head chef away.
    pub fn jump(&self, target: Target, note: &dyn Fn(String)) -> Result<Jumped> {
        let (name, ask) = match target {
            Target::Agent(name) => (name, None),
            Target::Sous(ask) => ("sous".to_owned(), ask),
        };
        // A fresh name for every jump, so no viewer is ever taken for another.
        let id = uuid::Uuid::new_v4().simple().to_string();
        let viewer = format!("board-{}", &id[..12]);
        // In its own Rex tab the sous gets no note of ours, so when nothing would be typed
        // there, say so here first and give the head chef a moment to read it.
        if let Some(tag) = &ask
            && client::check_tag(&self.home, &self.by, tag)? == Some(false)
        {
            let said = format!(
                "Nothing will be typed in the sous's tab: start your message with [{}]",
                tag.ask
            );
            note(said.clone());
            std::thread::sleep(READ_FIRST);
            return Ok(match client::jump(&self.home, &name, &viewer)? {
                None => Jumped::Elsewhere(said),
                // No longer in its own tab: show it, with nothing typed.
                Some(command) => Jumped::Inline {
                    command,
                    viewer,
                    ask: None,
                },
            });
        }
        let Some(command) = client::jump(&self.home, &name, &viewer)? else {
            // The sous's own Rex tab is in front now, so its tag can be asked for at once.
            let said = match ask {
                Some(tag) => tagged(
                    tag.ask,
                    client::tag_sous(
                        &self.home,
                        &self.by,
                        &tag,
                        None,
                        true,
                        client::VIEWER_ARRIVES,
                    ),
                ),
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

/// What the head chef needs to know about the tag he asked for. A failed request may have
/// typed it, so it reads like a paste whose outcome is unknown.
pub fn tagged(ask: AskId, result: Result<client::Tagged>) -> String {
    match result {
        Ok(client::Tagged::Typed) => format!("Typed [{ask}] in the sous's input; it is not sent"),
        Ok(client::Tagged::NotYet | client::Tagged::NotTyped) => {
            format!("Start your message to the sous with [{ask}]; nothing was typed")
        }
        Ok(client::Tagged::Unsure(why)) => {
            format!(
                "[{ask}] may have been typed in the sous's input; check it before you send ({why})"
            )
        }
        Err(error) => {
            format!(
                "[{ask}] may have been typed in the sous's input; check it before you send ({error:#})"
            )
        }
    }
}

/// The agent a cook jump from `item` shows, or why there is none.
pub fn agent_for(model: &Model, item: &super::Item) -> Result<String> {
    match model.cook_of(item) {
        Some(cook) => Ok(cook.to_owned()),
        None => bail!("no cook works on this row; pick a ticket, a report or a blocked cook"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        os::unix::net::UnixListener,
        sync::{Arc, Mutex},
        time::Instant,
    };

    /// A supervisor stand-in for a sous in its own Rex tab where nothing would be typed. It
    /// records each request's op with when it came.
    fn supervisor(home: &std::path::Path) -> Arc<Mutex<Vec<(String, Instant)>>> {
        let socket = crate::runtime::socket_path(home, "control.sock").unwrap();
        let _ = std::fs::remove_file(&socket);
        let listener = UnixListener::bind(&socket).unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let record = seen.clone();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut line = String::new();
                BufReader::new(&stream).read_line(&mut line).unwrap();
                let request: serde_json::Value = serde_json::from_str(&line).unwrap();
                let op = request["op"].as_str().unwrap().to_owned();
                let check = request["check"] == true;
                let answer = match op.as_str() {
                    "tag-sous" if check => {
                        serde_json::json!({"own_tab": true, "would_type": false})
                    }
                    "tag-sous" => serde_json::json!({"viewing": true, "typed": true}),
                    _ => serde_json::json!({"focused": "rex"}),
                };
                let label = if check { "check".to_owned() } else { op };
                record.lock().unwrap().push((label, Instant::now()));
                writeln!(stream, "{}", crate::protocol::stamp(&answer).unwrap()).unwrap();
            }
        });
        seen
    }

    #[test]
    fn the_board_says_nothing_will_be_typed_before_the_sous_tab_comes_forward() {
        let home = tempfile::tempdir().unwrap();
        let seen = supervisor(home.path());
        let jumper = Jumper::new(home.path().to_path_buf(), Caller::HeadChef, None);
        let noted = Mutex::new(None);
        let tag = Tag {
            ask: AskId(1),
            history: "h".into(),
        };
        let jumped = jumper
            .jump(Target::Sous(Some(tag)), &|said| {
                *noted.lock().unwrap() = Some((said, Instant::now()));
            })
            .unwrap();
        let (said, at) = noted
            .into_inner()
            .unwrap()
            .expect("no note before the jump");
        assert_eq!(
            said,
            "Nothing will be typed in the sous's tab: start your message with [A1]"
        );
        assert!(matches!(jumped, Jumped::Elsewhere(ref s) if *s == said));
        let seen = seen.lock().unwrap();
        let ops: Vec<_> = seen.iter().map(|(op, _)| op.as_str()).collect();
        assert_eq!(ops, ["check", "jump"], "nothing asked to type");
        assert!(
            seen[1].1 >= at + READ_FIRST,
            "the tab came forward before the note"
        );
    }
}
