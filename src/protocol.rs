//! The control-socket protocol between the CLI and the supervisor, and the version stamp it shares
//! with the persisted `state.json`.
//!
//! Every socket line and the state file carry `version`. A line or file without one is version 0,
//! the format written before the stamp existed, and reads exactly like the current version. Input
//! from a newer version is refused rather than half-understood, because a field this build does not
//! know may change what the request or state means. This module only encodes and decodes; it never
//! acts on a request.

use crate::board::{AskChanges, AskFilter, AskId, Choice, QuestionFilter, QuestionId, Reply};
use crate::session::Backend;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::path::PathBuf;

/// The format this build writes and the newest it reads.
/// Version 2 adds each agent's saved `permissions`; a version 1 binary would drop it on save.
/// Version 3 replaces the `unpause` request with `release` and drops `pause_until`.
pub const VERSION: u64 = 3;
/// The newest state file format this build writes and reads. Version 4 adds the board's asks,
/// questions and threads, which a version 3 binary would load and then drop.
pub const STATE_VERSION: u64 = 4;
/// The format a kitchen with the board off writes, in its state file and its answers, so a
/// release from before the board can read the one and take over from the other.
pub const BOARD_OFF_VERSION: u64 = 2;

/// The longest request line a supervisor reads, newline included; requests are small JSON
/// objects.
pub const MAX_REQUEST: usize = 1 << 20;

/// Who sent a board request, as the CLI found it in `KITCHEN_AGENT`. Unauthenticated: it keeps
/// honest callers in their lane, not a process that rewrites its own environment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Caller {
    /// A person's shell: no agent environment.
    HeadChef,
    /// This kitchen's own sous.
    Sous,
    /// Any other agent: a cook, or another kitchen's sous.
    Agent(String),
}

/// One control-socket request. Variant and field names are the wire format; old clients send them
/// without `version`, so fields they never sent need a default.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum Request {
    Wake,
    Open {
        #[serde(default)]
        resume: bool,
        #[serde(default)]
        attach: bool,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        effort: Option<String>,
        cwd: PathBuf,
        #[serde(default)]
        terminal_pid: Option<u32>,
        /// The Rex block that terminal is, when it is one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rex: Option<crate::rex::Place>,
    },
    Close,
    Suspend,
    Hire {
        #[serde(default)]
        backend: Backend,
        name: String,
        role: String,
        cwd: PathBuf,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        effort: Option<String>,
    },
    ClockOut {
        name: String,
    },
    Ticket {
        name: String,
        text: String,
        #[serde(default)]
        origin: Option<PathBuf>,
        #[serde(default)]
        reply_to: Option<String>,
        /// The ask in the receiving kitchen this ticket serves.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ask: Option<AskId>,
        /// Title for the ask a receiving kitchen creates for a peer ticket.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        new_ask: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        /// A peer ticket's ask on the sender's own board. The receiver doesn't use it; it is part
        /// of the request so a retry under the same request ID can't change the sender's link.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sender_ask: Option<AskId>,
        /// Only return what `request_id` already queued; never queue anything. A sender sets it
        /// when its own ask has closed since the first try, so a retry can repair a missing link
        /// but can't start new work for a closed ask.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        replay_only: bool,
    },
    /// Checks (no `ticket`) or records (with the queued `ticket`) a peer ticket the caller's own
    /// kitchen sends to `kitchen` for its ask `ask`.
    PeerTicket {
        kitchen: String,
        /// The receiving kitchen's folder.
        instance: PathBuf,
        #[serde(default)]
        ask: Option<AskId>,
        #[serde(default)]
        reply: bool,
        #[serde(default)]
        ticket: Option<String>,
        /// The peer ticket's request ID. A check that passed under it passes again for the
        /// same check, so retrying a send repairs its link even after the ask has closed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        /// With `reply` and a queued `ticket`: the peer ticket this kitchen received and has
        /// just answered.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        answer_to: Option<String>,
    },
    TicketRelink {
        ticket: String,
        ask: AskId,
        by: Caller,
    },
    AskCreate {
        title: String,
        #[serde(default)]
        parent: Option<AskId>,
        #[serde(default)]
        rank: Option<usize>,
        #[serde(default)]
        request_id: Option<String>,
        by: Caller,
    },
    AskUpdate {
        ask: AskId,
        changes: AskChanges,
        by: Caller,
    },
    /// Asks the sous, as a head-chef message, to refresh an ask's explainer.
    AskRefreshExplainer {
        ask: AskId,
        by: Caller,
        /// The board history the caller read its IDs from; a different one is refused.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        history: Option<String>,
    },
    AskList {
        #[serde(default)]
        state: AskFilter,
    },
    AskThread {
        ask: AskId,
    },
    AskMessage {
        ask: AskId,
        text: String,
        #[serde(default)]
        request_id: Option<String>,
        by: Caller,
        /// The board history the caller read its IDs from; a different one is refused.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        history: Option<String>,
    },
    QuestionFile {
        ask: AskId,
        text: String,
        options: Vec<Choice>,
        recommend: usize,
        #[serde(default)]
        request_id: Option<String>,
        by: Caller,
    },
    QuestionAnswer {
        question: QuestionId,
        reply: Reply,
        by: Caller,
        /// The board history the caller read its IDs from; a different one is refused.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        history: Option<String>,
    },
    QuestionWithdraw {
        question: QuestionId,
        #[serde(default)]
        reason: Option<String>,
        by: Caller,
    },
    QuestionList {
        #[serde(default)]
        ask: Option<AskId>,
        #[serde(default)]
        state: QuestionFilter,
    },
    Reports {
        #[serde(default)]
        ack: Option<String>,
    },
    Statusline,
    Release {
        name: String,
    },
    Status {
        #[serde(default)]
        full: bool,
    },
    /// Names, states, ids and times only (`status --metadata`). A supervisor that predates it
    /// refuses it as an unknown op, so the CLI never gets a full status in its place.
    StatusMetadata,
    Attach {
        #[serde(default)]
        name: Option<String>,
    },
    Peek {
        name: String,
        #[serde(default)]
        full: bool,
    },
    Press {
        name: String,
        key: String,
        expect: String,
    },
    /// The command that shows agent `name` through a viewer session of the caller's own,
    /// `viewer`, or, for an agent in a Rex tab of its own, brings that tab forward. Types nothing.
    Jump {
        name: String,
        viewer: String,
    },
    /// Types `[ask] ` in the sous's input, never pressing Enter, once the sous is in front
    /// (shown by `viewer`, or in its own Rex tab) and only while it is idle at an empty prompt.
    /// The text is built here from `ask`; a request can't choose it.
    TagSous {
        ask: AskId,
        #[serde(default)]
        viewer: Option<String>,
        /// Only say whether the sous runs in its own Rex tab and whether the tag would be
        /// typed there now; type nothing and bring nothing forward.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        check: bool,
        /// The board's last try: when nothing is typed, the viewer says so. Earlier tries that
        /// type nothing stay quiet, since a screen still redrawing can read as not empty.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        last: bool,
        by: Caller,
        /// The board history the caller read its IDs from; a different one is refused.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        history: Option<String>,
    },
    /// Ends viewer session `viewer` if it is still there.
    EndView {
        viewer: String,
    },
    /// Ends every board viewer session nobody is attached to.
    SweepViews,
    /// Keeps the connection open and streams a board snapshot now and after every saved change.
    Subscribe,
    /// Answers with one board snapshot of the current revision, as `Subscribe` sends first.
    Snapshot,
    Type {
        name: String,
        text: String,
        expect: String,
    },
    /// An `op` this build does not know; `decode_request` refuses it, so the supervisor never sees it.
    #[serde(other)]
    Unknown,
}

impl Request {
    /// The board history a board write was made under, for the writes that carry one.
    pub fn history(&self) -> Option<&str> {
        match self {
            Request::AskRefreshExplainer { history, .. }
            | Request::AskMessage { history, .. }
            | Request::QuestionAnswer { history, .. }
            | Request::TagSous { history, .. } => history.as_deref(),
            _ => None,
        }
    }
}

/// Puts `version` first, ahead of the body's own fields.
#[derive(Serialize)]
struct Versioned<'a, T> {
    version: u64,
    #[serde(flatten)]
    body: &'a T,
}

/// Serializes `body`, which must be a JSON object, with the current version stamp.
pub fn stamp<T: Serialize>(body: &T) -> Result<Value> {
    stamp_as(body, VERSION)
}

/// `stamp` with an older `version`, for a body that holds nothing newer than it.
pub fn stamp_as<T: Serialize>(body: &T, version: u64) -> Result<Value> {
    Ok(serde_json::to_value(Versioned { version, body })?)
}

/// `stamp`, written straight to one JSON line ending in a newline, for bodies too large to go
/// through a `Value` first.
pub fn stamped_line<T: Serialize>(body: &T) -> Result<String> {
    let mut line = serde_json::to_string(&Versioned {
        version: VERSION,
        body,
    })?;
    line.push('\n');
    Ok(line)
}

/// Reads a stamped object as `T`, refusing a version newer than this build. `what` names the input
/// in the error.
pub fn read<T: DeserializeOwned>(value: Value, what: &str) -> Result<T> {
    read_up_to(value, what, VERSION)
}

/// `read` for a state file, whose format can be newer than the wire's.
pub fn read_state<T: DeserializeOwned>(value: Value, what: &str) -> Result<T> {
    read_up_to(value, what, STATE_VERSION)
}

/// `read` for a build whose newest format is `newest`, so tests can show what an older build does.
fn read_up_to<T: DeserializeOwned>(value: Value, what: &str, newest: u64) -> Result<T> {
    let version = version_of(&value, what)?;
    if version > newest {
        bail!(
            "UNSUPPORTED: {what} uses kitchen format version {version}, but this kitchen reads up to version {newest}; run kitchen update so every kitchen binary is current"
        );
    }
    serde_json::from_value(value).with_context(|| format!("invalid {what}"))
}

pub fn version_of(value: &Value, what: &str) -> Result<u64> {
    match value.get("version") {
        None => Ok(0),
        Some(version) => version
            .as_u64()
            .with_context(|| format!("{what} has an invalid version")),
    }
}

/// Decodes a request in the supervisor of the kitchen with id `kitchen`. A newer request means the
/// CLI was updated while this supervisor kept running the old build, so the refusal says how to
/// restart it; its agents keep running and the restarted supervisor picks them up. The restart
/// command names the kitchen by ID because the caller may have selected it from another folder,
/// and a name could match a different kitchen.
pub fn decode_request(line: &str, kitchen: &str) -> Result<Request> {
    let value: Value = serde_json::from_str(line).context("invalid request")?;
    let version = version_of(&value, "request")?;
    if version > VERSION {
        let pid = std::process::id();
        bail!(
            "UNSUPPORTED: this kitchen's supervisor (pid {pid}) runs an older build and reads up to format version {VERSION}, but the request uses version {version}. Restart it with kill {pid}, then kitchen --kitchen-id {kitchen} open --resume."
        );
    }
    let op = value.get("op").cloned().unwrap_or(Value::Null);
    match serde_json::from_value(value).context("invalid request")? {
        Request::Unknown => bail!("UNSUPPORTED: this kitchen doesn't know the request op {op}."),
        request => Ok(request),
    }
}

/// A supervisor's answer that it refused a request, so nothing was done; any other failure of a
/// request leaves open whether it was.
/// It holds the message and the format version the answer was stamped with.
#[derive(Debug)]
pub struct Refusal(pub String, pub u64);
impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Refusal {}

/// Returns a supervisor response line as JSON, or its error message as a `Refusal`.
pub fn decode_response(line: &str) -> Result<Value> {
    let response: Value = serde_json::from_str(line).context("invalid supervisor response")?;
    let version = version_of(&response, "supervisor response")?;
    let response: Value = read(response, "supervisor response")?;
    if let Some(error) = response.get("error") {
        let error = error.as_str().unwrap_or("request failed");
        return Err(Refusal(error.into(), version).into());
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_malformed_version_stamp_is_refused_without_quoting_it() {
        for line in [
            r#"{"version":"SECRET","metadata":1,"kitchen_id":"k","sous":null,"agents":[],"tickets":[],"reports":[]}"#,
            r#"{"version":{"SECRET":1},"metadata":1,"kitchen_id":"k","sous":null,"agents":[],"tickets":[],"reports":[]}"#,
            r#"{"version":-1,"metadata":1,"kitchen_id":"k","sous":null,"agents":[],"tickets":[],"reports":[]}"#,
        ] {
            let err = format!("{:#}", decode_response(line).unwrap_err());
            assert!(err.contains("invalid version"), "{err}");
            assert!(!err.contains("SECRET") && !err.contains("-1"), "{err}");
        }
    }

    use super::*;
    use serde_json::json;

    const KITCHEN: &str = "0d6e63e0fe482ea7";

    const V0: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/v0");

    fn fixture(name: &str) -> String {
        std::fs::read_to_string(format!("{V0}/{name}")).unwrap()
    }

    #[test]
    fn unversioned_requests_decode_and_reencode_with_only_a_version_added() {
        for line in fixture("requests.jsonl").lines() {
            let request = decode_request(line, KITCHEN).unwrap();
            let mut encoded = stamp(&request).unwrap();
            assert_eq!(encoded["version"], json!(VERSION));
            encoded.as_object_mut().unwrap().remove("version");
            assert_eq!(encoded, serde_json::from_str::<Value>(line).unwrap());
        }
    }

    #[test]
    fn requests_round_trip_with_wire_names_and_defaults() {
        assert_eq!(
            stamp(&Request::ClockOut { name: "eng".into() }).unwrap(),
            json!({"version":VERSION,"op":"clock-out","name":"eng"})
        );
        // Fields an older client never sent fall back to their defaults.
        assert_eq!(
            decode_request(
                r#"{"op":"hire","name":"eng","role":"qa","cwd":"/w"}"#,
                KITCHEN
            )
            .unwrap(),
            Request::Hire {
                backend: Backend::Claude,
                name: "eng".into(),
                role: "qa".into(),
                cwd: "/w".into(),
                model: None,
                effort: None,
            }
        );
        for request in [
            Request::Wake,
            Request::Open {
                resume: true,
                attach: false,
                model: Some("opus".into()),
                effort: None,
                cwd: "/w".into(),
                terminal_pid: Some(42),
                rex: Some(crate::rex::Place {
                    session: "session:1".into(),
                    block: "block:2".into(),
                    bin: None,
                }),
            },
            Request::Status { full: true },
            Request::StatusMetadata,
            Request::Attach { name: None },
            Request::Press {
                name: "eng".into(),
                key: "Enter".into(),
                expect: "Trust".into(),
            },
        ] {
            let line = stamp(&request).unwrap().to_string();
            assert_eq!(decode_request(&line, KITCHEN).unwrap(), request);
        }
    }

    #[test]
    fn newer_versions_are_refused_by_name() {
        let next = VERSION + 1;
        let error =
            decode_request(&json!({"version":next,"op":"wake"}).to_string(), KITCHEN).unwrap_err();
        let pid = std::process::id();
        assert_eq!(
            format!("{error:#}"),
            format!(
                "UNSUPPORTED: this kitchen's supervisor (pid {pid}) runs an older build and reads up to format version {VERSION}, but the request uses version {next}. Restart it with kill {pid}, then kitchen --kitchen-id {KITCHEN} open --resume."
            )
        );
        let error = decode_response(&json!({"version":next,"ok":true}).to_string()).unwrap_err();
        assert!(format!("{error:#}").contains(&format!(
            "supervisor response uses kitchen format version {next}"
        )));
        let error = read::<crate::state::State>(json!({"version":next}), "state file").unwrap_err();
        assert!(
            format!("{error:#}")
                .contains(&format!("state file uses kitchen format version {next}"))
        );
        assert!(decode_request(r#"{"version":"1","op":"wake"}"#, KITCHEN).is_err());
    }

    #[test]
    fn every_fixture_loads() {
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures");
        let mut loaded = 0;
        for dir in std::fs::read_dir(root).unwrap() {
            let dir = dir.unwrap().path();
            for file in std::fs::read_dir(&dir).unwrap() {
                let path = file.unwrap().path();
                let text = std::fs::read_to_string(&path).unwrap();
                let name = path.file_name().unwrap().to_str().unwrap();
                match name {
                    "state.json" => {
                        read::<crate::state::State>(serde_json::from_str(&text).unwrap(), name)
                            .map(drop)
                    }
                    "requests.jsonl" => text
                        .lines()
                        .try_for_each(|l| decode_request(l, KITCHEN).map(drop)),
                    // A response carrying an error is still a readable response.
                    "responses.jsonl" => text.lines().try_for_each(|l| {
                        read::<Value>(serde_json::from_str(l).unwrap(), name).map(drop)
                    }),
                    _ => panic!("no loader for fixture {}", path.display()),
                }
                .unwrap_or_else(|e| panic!("{}: {e:#}", path.display()));
                loaded += 1;
            }
        }
        assert!(loaded >= 4, "loaded {loaded} fixtures");
    }

    #[test]
    fn unknown_ops_are_refused_by_name_not_as_a_serde_error() {
        for line in [
            json!({"version":VERSION,"op":"frobnicate","name":"eng"}),
            json!({"op":"frobnicate"}),
        ] {
            let error = decode_request(&line.to_string(), KITCHEN).unwrap_err();
            assert_eq!(
                format!("{error:#}"),
                "UNSUPPORTED: this kitchen doesn't know the request op \"frobnicate\"."
            );
        }
        // A newer request with an op this build lacks gets the restart hint, not this refusal.
        let error = decode_request(
            &json!({"version":VERSION + 1,"op":"frobnicate"}).to_string(),
            KITCHEN,
        )
        .unwrap_err();
        assert!(
            format!("{error:#}").contains("Restart it with kill"),
            "{error:#}"
        );
    }

    #[test]
    fn unversioned_responses_stay_readable() {
        let lines: Vec<_> = fixture("responses.jsonl")
            .lines()
            .map(decode_response)
            .collect();
        let [brief, full, ticket, unknown] = lines.as_slice() else {
            panic!("expected four fixture responses");
        };
        assert_eq!(brief.as_ref().unwrap()["agents"][1]["state"], "busy");
        assert_eq!(full.as_ref().unwrap()["agents"][1]["agent"]["busy"], true);
        assert_eq!(ticket.as_ref().unwrap()["status"], "queued");
        assert!(
            unknown
                .as_ref()
                .unwrap_err()
                .to_string()
                .starts_with("unknown cook nobody")
        );
    }

    #[test]
    fn unversioned_state_loads_and_round_trips_stamped() {
        let state: crate::state::State = read(
            serde_json::from_str(&fixture("state.json")).unwrap(),
            "state file",
        )
        .unwrap();
        assert_eq!(state.agents["worker"].active.as_deref(), Some("7c8a599a"));
        assert_eq!(state.tickets.len(), 4);
        assert_eq!(state.reports.len(), 1);
        let saved = stamp(&state).unwrap();
        assert_eq!(saved["version"], json!(VERSION));
        let reloaded: crate::state::State = read(saved.clone(), "state file").unwrap();
        assert_eq!(stamp(&reloaded).unwrap(), saved);
    }

    #[test]
    fn board_state_round_trips_and_a_version_2_build_refuses_it() {
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/v3/state.json");
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(root).unwrap()).unwrap();
        let mut state: crate::state::State = read(saved.clone(), "state file").unwrap();
        state.fold_board_times();
        assert_eq!(state.board.asks.len(), 3);
        assert_eq!(state.tickets[0].ask, Some(crate::board::AskId(2)));
        assert!(state.agents["sous"].board);
        // The file predates queue and arrival times: the board's own times become them.
        let mut expected = saved.clone();
        for (list, time) in [("tickets", "queued_at"), ("reports", "received_at")] {
            for item in expected[list].as_array_mut().unwrap() {
                let item = item.as_object_mut().unwrap();
                let at = item.remove("created_at").unwrap_or(Value::Null);
                item.insert(time.into(), at);
            }
        }
        assert!(expected["tickets"][0]["queued_at"].is_u64());
        // Since it was saved, agents gave up `pause_until` for `released` and `reported_turns`,
        // and reports their `screen`.
        for agent in expected["agents"].as_object_mut().unwrap().values_mut() {
            let agent = agent.as_object_mut().unwrap();
            agent.remove("pause_until");
            agent.insert("released".into(), Value::Null);
            agent.insert("reported_turns".into(), Value::Null);
        }
        for report in expected["reports"].as_array_mut().unwrap() {
            report.as_object_mut().unwrap().remove("screen");
        }
        assert_eq!(stamp(&state).unwrap(), expected);
        let error = read_up_to::<Value>(saved, "state file", 2).unwrap_err();
        assert!(
            format!("{error:#}").contains("uses kitchen format version 3"),
            "{error:#}"
        );
    }

    #[test]
    fn a_board_state_file_is_refused_by_a_build_that_reads_up_to_3() {
        let mut state = crate::state::State::default();
        state.board.on = true;
        state
            .create_ask("Ship", None, None, crate::board::Source::HeadChef)
            .unwrap();
        let saved = stamp_as(&state, STATE_VERSION).unwrap();
        // Release 8 reads up to 3 and ignores fields it doesn't know, so a version it accepts
        // would lose the board on its next save.
        let error = read_up_to::<Value>(saved, "state file", 3).unwrap_err();
        assert!(
            format!("{error:#}").contains("uses kitchen format version 4"),
            "{error:#}"
        );
    }

    #[test]
    fn agents_saved_before_version_2_load_as_auto() {
        let mut state: Value = serde_json::from_str(&fixture("state.json")).unwrap();
        assert!(!state["agents"].as_object().unwrap().is_empty());
        for version in [None, Some(1)] {
            if let Some(version) = version {
                state["version"] = json!(version);
            }
            let loaded: crate::state::State = read(state.clone(), "state file").unwrap();
            for agent in loaded.agents.values() {
                assert_eq!(agent.permissions, crate::settings::Permissions::Auto);
            }
        }
    }
}
