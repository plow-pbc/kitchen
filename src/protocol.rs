//! The control-socket protocol between the CLI and the supervisor, and the version stamp it shares
//! with the persisted `state.json`.
//!
//! Every socket line and the state file carry `version`. A line or file without one is version 0,
//! the format written before the stamp existed, and reads exactly like the current version. Input
//! from a newer version is refused rather than half-understood, because a field this build does not
//! know may change what the request or state means. This module only encodes and decodes; it never
//! acts on a request.

use crate::session::Backend;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::path::PathBuf;

/// The format this build writes and the newest it reads.
/// Version 2 adds each agent's saved `permissions`; a version 1 binary would drop it on save.
pub const VERSION: u64 = 2;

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
    },
    Reports {
        #[serde(default)]
        ack: Option<String>,
    },
    Statusline,
    Unpause {
        name: String,
    },
    Status {
        #[serde(default)]
        full: bool,
    },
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
    /// An `op` this build does not know; `decode_request` refuses it, so the supervisor never sees it.
    #[serde(other)]
    Unknown,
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
    Ok(serde_json::to_value(Versioned {
        version: VERSION,
        body,
    })?)
}

/// Reads a stamped object as `T`, refusing a version newer than this build. `what` names the input
/// in the error.
pub fn read<T: DeserializeOwned>(value: Value, what: &str) -> Result<T> {
    read_or_refuse(
        value,
        what,
        "run kitchen update so every kitchen binary is current",
    )
}

fn read_or_refuse<T: DeserializeOwned>(value: Value, what: &str, recovery: &str) -> Result<T> {
    let version = match value.get("version") {
        None => 0,
        Some(version) => version
            .as_u64()
            .with_context(|| format!("{what} has an invalid version: {version}"))?,
    };
    if version > VERSION {
        bail!(
            "UNSUPPORTED: {what} uses kitchen format version {version}, but this kitchen reads up to version {VERSION}; {recovery}"
        );
    }
    serde_json::from_value(value).with_context(|| format!("invalid {what}"))
}

/// Decodes a request in the supervisor. A newer request means the CLI was updated while this
/// supervisor kept running the old build, so the refusal says how to restart it; its agents keep
/// running and the restarted supervisor picks them up.
pub fn decode_request(line: &str) -> Result<Request> {
    let pid = std::process::id();
    let recovery = format!(
        "this kitchen's supervisor (pid {pid}) runs an older build; restart it with kill {pid}, then kitchen open --resume"
    );
    let value: Value = serde_json::from_str(line).context("invalid request")?;
    let version = value.get("version").cloned().unwrap_or(json!(0));
    let op = value.get("op").cloned().unwrap_or(Value::Null);
    let request = read_or_refuse(value, "request", &recovery)?;
    if request == Request::Unknown {
        bail!(
            "UNSUPPORTED: request op {op} at kitchen format version {version} is unknown to this kitchen, which reads up to version {VERSION}; {recovery}"
        );
    }
    Ok(request)
}

/// Returns a supervisor response line as JSON, or its error message as an error.
pub fn decode_response(line: &str) -> Result<Value> {
    let response: Value = read(
        serde_json::from_str(line).context("invalid supervisor response")?,
        "supervisor response",
    )?;
    if let Some(error) = response.get("error") {
        bail!("{}", error.as_str().unwrap_or("request failed"));
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const V0: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/v0");

    fn fixture(name: &str) -> String {
        std::fs::read_to_string(format!("{V0}/{name}")).unwrap()
    }

    #[test]
    fn unversioned_requests_decode_and_reencode_with_only_a_version_added() {
        for line in fixture("requests.jsonl").lines() {
            let request = decode_request(line).unwrap();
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
            decode_request(r#"{"op":"hire","name":"eng","role":"qa","cwd":"/w"}"#).unwrap(),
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
            },
            Request::Status { full: true },
            Request::Attach { name: None },
            Request::Press {
                name: "eng".into(),
                key: "Enter".into(),
                expect: "Trust".into(),
            },
        ] {
            let line = stamp(&request).unwrap().to_string();
            assert_eq!(decode_request(&line).unwrap(), request);
        }
    }

    #[test]
    fn newer_versions_are_refused_by_name() {
        let next = VERSION + 1;
        let error = decode_request(&json!({"version":next,"op":"wake"}).to_string()).unwrap_err();
        let pid = std::process::id();
        assert_eq!(
            format!("{error:#}"),
            format!(
                "UNSUPPORTED: request uses kitchen format version {next}, but this kitchen reads up to version {VERSION}; this kitchen's supervisor (pid {pid}) runs an older build; restart it with kill {pid}, then kitchen open --resume"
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
        assert!(decode_request(r#"{"version":"1","op":"wake"}"#).is_err());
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
                    "requests.jsonl" => text.lines().try_for_each(|l| decode_request(l).map(drop)),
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
    fn unknown_ops_get_the_version_refusal_not_a_serde_error() {
        let pid = std::process::id();
        for (line, version) in [
            (
                json!({"version":VERSION,"op":"frobnicate","name":"eng"}),
                VERSION,
            ),
            (json!({"op":"frobnicate"}), 0),
        ] {
            let error = decode_request(&line.to_string()).unwrap_err();
            assert_eq!(
                format!("{error:#}"),
                format!(
                    "UNSUPPORTED: request op \"frobnicate\" at kitchen format version {version} is unknown to this kitchen, which reads up to version {VERSION}; this kitchen's supervisor (pid {pid}) runs an older build; restart it with kill {pid}, then kitchen open --resume"
                )
            );
        }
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
