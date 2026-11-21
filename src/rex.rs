//! The sous's own terminal when that terminal is a Rex block: where it is, and the few things
//! kitchen does there. Only this module names Rex.
//!
//! `kitchen open` run in a Rex tab records the block it runs in, and the board can open a jump
//! in a split of a Rex session. Before it types anything,
//! kitchen checks that the block's foreground process is still the sous, that the program in it
//! asked for bracketed paste, and pastes text as one bracketed paste. It never presses Enter.

use crate::session::NotPasted;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{path::PathBuf, process::Command};

/// A Rex block, named by its session and block IDs as Rex gives them to the block's programs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Place {
    pub session: String,
    pub block: String,
    /// The `rex` command in the Rex install that runs the block.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bin: Option<PathBuf>,
}

/// The Rex block this process runs in, read from `var`, the process environment. None outside
/// Rex, and inside a multiplexer running in Rex, whose panes are not the block.
pub fn here(var: impl Fn(&str) -> Option<String>) -> Option<Place> {
    if var("TERM_PROGRAM").as_deref() != Some("rex") || var("TMUX").is_some() {
        return None;
    }
    Some(Place {
        session: var("REX_SESSION")?,
        block: var("REX_BLOCK")?,
        bin: var("REX_BIN_DIR").map(|dir| PathBuf::from(dir).join("rex")),
    })
}

impl Place {
    fn run(&self, args: &[&str]) -> Result<String> {
        let bin = self.bin.clone().unwrap_or_else(|| "rex".into());
        let out = Command::new(&bin)
            .args(args)
            .args(["-s", &self.session])
            .output()
            .with_context(|| format!("could not run {}", bin.display()))?;
        if !out.status.success() {
            bail!("rex: {}", String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    fn call(&self, method: &str, args: Option<&Value>) -> Result<Value> {
        let args = args.map(Value::to_string);
        let mut command = vec!["block", "call", "-b", &self.block, method];
        command.extend(args.as_deref());
        serde_json::from_str(&self.run(&command)?).context("rex sent no JSON")
    }

    /// The process the block's terminal runs in its foreground.
    pub fn foreground(&self) -> Result<u32> {
        foreground_of(&self.call("process", None)?)
    }

    /// The block's screen and scrollback as plain text.
    pub fn screen(&self) -> Result<String> {
        self.run(&["capture", "-b", &self.block, "--trim"])
    }

    /// Pastes `text` as one bracketed paste into the program `pid`. Rex can't make a write
    /// conditional, so the block's foreground process and its paste mode are checked again
    /// just before the write; any change since refuses it.
    pub fn paste(&self, pid: u32, text: &str) -> Result<(), NotPasted> {
        // A paste is text only: a newline in it would be Enter.
        if text.chars().any(char::is_control) {
            return Err(anyhow::anyhow!("refusing to paste control characters").into());
        }
        self.ready(pid)?;
        let data = format!("\u{1b}[200~{text}\u{1b}[201~");
        self.call("write", Some(&json!({ "data": data })))
            .map_err(NotPasted::Unknown)?;
        Ok(())
    }

    /// Whether a paste may go to the program `pid` now: it still runs the block, and it
    /// turned bracketed paste on.
    pub fn ready(&self, pid: u32) -> Result<()> {
        may_write(
            &self.call("process", None)?,
            &self.call("modes", None)?,
            pid,
        )
    }

    /// Brings the block to the front of its Rex window.
    pub fn focus(&self) -> Result<()> {
        self.run(&["focus", &self.block])?;
        Ok(())
    }
}

/// Runs `command` in a new block split from the focused one in Rex session `session`.
pub fn split(session: &str, label: &str, command: &[String]) -> Result<()> {
    let out = Command::new("rex")
        .args([
            "split",
            "-s",
            session,
            "--shell=none",
            "--label",
            label,
            "--",
        ])
        .args(command)
        .output()
        .context("could not run rex split")?;
    if !out.status.success() {
        bail!("rex split: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

/// Whether a paste may go to the block whose `process` and `modes` Rex just gave: its
/// foreground process is still `pid`, and that program turned bracketed paste on.
fn may_write(process: &Value, modes: &Value, pid: u32) -> Result<()> {
    if foreground_of(process)? != pid {
        bail!("the Rex block no longer runs the process it did");
    }
    if !bracketed_of(modes) {
        bail!("the program in the Rex block has not turned on bracketed paste");
    }
    Ok(())
}

fn foreground_of(process: &Value) -> Result<u32> {
    process["foreground"]["pid"]
        .as_u64()
        .and_then(|pid| u32::try_from(pid).ok())
        .context("the Rex block runs no foreground process")
}

fn bracketed_of(modes: &Value) -> bool {
    modes["modes"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|mode| mode["name"] == "bracketed_paste" && mode["set"] == true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |key| map.get(key).cloned()
    }

    #[test]
    fn only_a_process_running_straight_in_a_rex_block_has_a_place() {
        let rex = [
            ("TERM_PROGRAM", "rex"),
            ("REX_SESSION", "session:1"),
            ("REX_BLOCK", "block:2"),
            ("REX_BIN_DIR", "/rex/bin"),
        ];
        assert_eq!(
            here(env(&rex)),
            Some(Place {
                session: "session:1".into(),
                block: "block:2".into(),
                bin: Some("/rex/bin/rex".into()),
            })
        );
        let mut in_tmux = rex.to_vec();
        in_tmux.push(("TMUX", "/tmp/tmux-501/default,1,0"));
        assert_eq!(here(env(&in_tmux)), None, "a tmux pane is not the block");
        assert_eq!(here(env(&rex[1..])), None, "not a Rex terminal");
        assert_eq!(here(env(&rex[..2])), None, "no block named");
    }

    #[test]
    fn rex_answers_read_as_the_foreground_pid_and_the_paste_mode() {
        let process = json!({"foreground": {"pid": 70292, "name": "claude"}});
        assert_eq!(foreground_of(&process).unwrap(), 70292);
        assert!(foreground_of(&json!({"last_exit": 0})).is_err());
        let modes =
            |set| json!({"modes": [{"name": "bracketed_paste", "number": 2004, "set": set}]});
        assert!(bracketed_of(&modes(true)));
        assert!(!bracketed_of(&modes(false)));
    }

    #[test]
    fn a_paste_waits_for_the_same_process_with_bracketed_paste_on() {
        let process = |pid| json!({"foreground": {"pid": pid}});
        let modes = |set| json!({"modes": [{"name": "bracketed_paste", "set": set}]});
        assert!(may_write(&process(70292), &modes(true), 70292).is_ok());
        let replaced = may_write(&process(80001), &modes(true), 70292).unwrap_err();
        assert!(
            replaced.to_string().contains("no longer runs"),
            "{replaced}"
        );
        assert!(may_write(&process(70292), &modes(false), 70292).is_err());
        assert!(may_write(&json!({"last_exit": 0}), &modes(true), 70292).is_err());
    }
}
