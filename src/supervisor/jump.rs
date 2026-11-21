//! Jumps from the board to an agent's own screen, and the one thing a jump may type: the tag
//! of an ask, `[A3] `, in the sous's input, never followed by Enter.
//!
//! A jump never types by itself. The board asks for the tag only once the sous is in front, and
//! the tag is typed only when every check passes just before the paste: the caller is the head
//! chef, the ask exists, the sous is idle, its adapter positively reads an empty input with
//! nothing open below it, and its terminal turned bracketed paste on. Anything else types
//! nothing, and the board tells the head chef to start his message with the tag himself.

use super::{Supervisor, adapter};
use crate::{board::AskId, protocol::Caller, session::Handle};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

impl Supervisor {
    pub(super) fn jump(&mut self, name: &str, viewer: &str) -> Result<Value> {
        let a = self
            .state
            .agents
            .get(name)
            .with_context(|| self.unknown_agent(name))?;
        match (&a.handle, &a.rex) {
            (Handle::Hosted(h), _) => Ok(json!({"jump": self.host.jump(h, viewer)?})),
            (Handle::Terminal(process), Some(place)) => {
                if place.foreground()? != process.pid {
                    bail!("Switch to {name}'s terminal: its Rex tab no longer runs {name}.");
                }
                place.focus()?;
                Ok(json!({"focused": "rex"}))
            }
            _ => bail!(
                "Switch to {name}'s terminal: {name} runs in a terminal of its own, outside the kitchen's sessions."
            ),
        }
    }

    /// Types `[ask] ` in the sous's input when that is sure to land as typed input there.
    pub(super) fn tag_sous(
        &mut self,
        ask: AskId,
        viewer: Option<&str>,
        check: bool,
        last: bool,
        by: &Caller,
    ) -> Result<Value> {
        if *by != Caller::HeadChef {
            bail!("Refused: only the head chef's board types in the sous's input.");
        }
        if !self.state.board.on {
            return Err(self.board_off());
        }
        self.state.board.ask(ask)?;
        let text = format!("[{ask}] ");
        let a = self
            .state
            .agents
            .get("sous")
            .with_context(|| self.unknown_agent("sous"))?;
        let alive = a.handle.alive(&mut *self.host);
        let idle = a.state(alive) == "idle";
        let input = adapter(&mut self.claude, &mut self.codex, a.backend);
        if check {
            // Whether a tag would land if the sous's own Rex tab came forward now.
            return Ok(match (&a.handle, &a.rex) {
                (Handle::Terminal(process), Some(place)) => json!({
                    "own_tab": true,
                    "would_type": place.foreground().is_ok_and(|pid| pid == process.pid)
                        && idle
                        && place
                            .screen()
                            .is_ok_and(|screen| input.input_is_empty(&screen)),
                }),
                _ => json!({"own_tab": false}),
            });
        }
        let typed = match (&a.handle, &a.rex, viewer) {
            (Handle::Hosted(h), _, Some(viewer)) => {
                // Not in front yet: the board asks again shortly.
                if !self.host.viewing(h, viewer)? {
                    return Ok(json!({"viewing": false, "typed": false}));
                }
                let typed = idle
                    && self
                        .host
                        .screen(h, false)
                        .is_ok_and(|screen| input.input_is_empty(&screen))
                    && self.host.paste(h, &text).is_ok();
                let note = if typed {
                    Some(format!(
                        "[{ask}] is typed in the sous's input: finish your message, then press Enter"
                    ))
                } else {
                    last.then(|| format!("Nothing was typed: start your message with [{ask}]"))
                };
                if let Some(note) = note {
                    let _ = self.host.tell(viewer, &note);
                }
                typed
            }
            (Handle::Terminal(process), Some(place), None) => {
                place.foreground()? == process.pid
                    && idle
                    && place
                        .screen()
                        .is_ok_and(|screen| input.input_is_empty(&screen))
                    && place.paste(process.pid, &text).is_ok()
            }
            _ => bail!("the sous isn't in front of a viewer the board opened"),
        };
        Ok(json!({"viewing": true, "typed": typed}))
    }
}
