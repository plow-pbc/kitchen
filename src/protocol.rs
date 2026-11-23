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
use serde_json::Value;
use std::path::PathBuf;

/// The format this build writes and the newest it reads.
/// Version 2 adds each agent's saved `permissions`; a version 1 binary would drop it on save.
pub const VERSION: u64 = 2;
/// The `status --metadata` reply's schema version, carried in its `metadata` field. A supervisor
/// older than the flag ignores it and answers with the full status, which has no such field.
pub const METADATA: u64 = 1;

/// Checks that a `status --metadata` reply is exactly the metadata shape, so a full status (from a
/// supervisor that predates the flag, with its ticket, report and blocked text) is never printed.
pub fn check_metadata(reply: &Value) -> Result<()> {
    /// What one field may hold: no object or array anywhere but the three row lists.
    #[derive(Clone, Copy)]
    enum Kind {
        Marker,
        Str,
        StrOrNull,
        Bool,
        UintOrNull,
        Rows(&'static [(&'static str, Kind)]),
    }
    fn fits(v: &Value, kind: Kind) -> bool {
        match kind {
            Kind::Marker => *v == METADATA,
            Kind::Str => v.is_string(),
            Kind::StrOrNull => v.is_string() || v.is_null(),
            Kind::Bool => v.is_boolean(),
            Kind::UintOrNull => v.is_u64() || v.is_null(),
            Kind::Rows(schema) => v
                .as_array()
                .is_some_and(|rows| rows.iter().all(|r| exactly(r, schema))),
        }
    }
    /// Exactly these fields, no more and no other, each of its kind.
    fn exactly(v: &Value, schema: &[(&str, Kind)]) -> bool {
        v.as_object().is_some_and(|o| {
            o.len() == schema.len()
                && schema
                    .iter()
                    .all(|(k, kind)| o.get(*k).is_some_and(|f| fits(f, *kind)))
        })
    }
    use Kind::*;
    // The top level may also carry the wire's `version` stamp, which decode_response checked; rows may not.
    let mut top = reply.clone();
    if let Some(o) = top.as_object_mut() {
        o.remove("version");
    }
    let ok = exactly(
        &top,
        &[
            ("metadata", Marker),
            ("kitchen_id", StrOrNull),
            ("sous", StrOrNull),
            (
                "agents",
                Rows(&[
                    ("name", Str),
                    ("role", Str),
                    ("state", Str),
                    ("busy", Bool),
                    ("sous", StrOrNull),
                ]),
            ),
            (
                "tickets",
                Rows(&[
                    ("id", Str),
                    ("from", StrOrNull),
                    ("to", Str),
                    ("state", Str),
                    ("first_seen", UintOrNull),
                ]),
            ),
            (
                "reports",
                Rows(&[
                    ("id", Str),
                    ("from", Str),
                    ("to", StrOrNull),
                    ("ticket", StrOrNull),
                    ("outcome", Str),
                    ("first_seen", UintOrNull),
                ]),
            ),
        ],
    );
    if !ok {
        bail!(
            "This kitchen's supervisor answered without the metadata view, so it is older than status --metadata. Nothing was printed; reopen the kitchen on this build."
        );
    }
    Ok(())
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
        // Left out when false, so a plain status request is unchanged on the wire.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        metadata: bool,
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
    let version = version_of(&value, what)?;
    if version > VERSION {
        bail!(
            "UNSUPPORTED: {what} uses kitchen format version {version}, but this kitchen reads up to version {VERSION}; run kitchen update so every kitchen binary is current"
        );
    }
    serde_json::from_value(value).with_context(|| format!("invalid {what}"))
}

fn version_of(value: &Value, what: &str) -> Result<u64> {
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
    #[test]
    fn metadata_check_refuses_a_full_status_from_an_older_supervisor() {
        let legacy = json!({"version":2,"kitchen":{"name":"k"},"agents":[{"name":"eng","state":"blocked","blocked":{"id":"b1","reason":"SECRET BLOCKED REASON","since":1,"reported":false}}],"unread":0});
        let err = check_metadata(&legacy).unwrap_err().to_string();
        assert!(err.contains("older than status --metadata") && !err.contains("SECRET"));
        let good = json!({"version":2,"metadata":METADATA,"kitchen_id":"k","sous":"sous","agents":[{"name":"sous","role":"sous","state":"idle","busy":false,"sous":null}],"tickets":[],"reports":[]});
        check_metadata(&good).unwrap();
        for bad in [
            json!({"version":2,"metadata":2,"kitchen_id":"k","sous":null,"agents":[],"tickets":[],"reports":[]}),
            json!({"version":2,"metadata":METADATA,"kitchen_id":"k","sous":null,"agents":[],"tickets":[],"reports":[],"text":"x"}),
            json!({"version":2,"metadata":METADATA,"kitchen_id":"k","sous":null,"agents":[{"name":"eng","role":"eng","state":"idle","busy":false,"sous":"sous","blocked":{}}],"tickets":[],"reports":[]}),
            // a version stamp belongs only at the top level
            json!({"version":2,"metadata":METADATA,"kitchen_id":"k","sous":null,"agents":[{"version":2,"name":"eng","role":"eng","state":"idle","busy":false,"sous":"sous"}],"tickets":[],"reports":[]}),
            // no object or array in any field
            json!({"version":2,"metadata":METADATA,"kitchen_id":"k","sous":null,"agents":[{"name":"eng","role":{"text":"SECRET"},"state":"idle","busy":false,"sous":"sous"}],"tickets":[],"reports":[]}),
            json!({"version":2,"metadata":METADATA,"kitchen_id":"k","sous":null,"agents":[],"tickets":[{"id":"t","from":["x"],"to":"eng","state":"queued","first_seen":1}],"reports":[]}),
            json!({"version":2,"metadata":METADATA,"kitchen_id":{"id":"k"},"sous":null,"agents":[],"tickets":[],"reports":[]}),
            json!({"version":2,"metadata":METADATA,"kitchen_id":"k","sous":null,"agents":[{"name":"eng","role":"eng","state":"idle","busy":"yes","sous":"sous"}],"tickets":[],"reports":[]}),
            json!({"version":2,"metadata":METADATA,"kitchen_id":"k","sous":null,"agents":[],"tickets":[],"reports":[{"id":"r","from":"eng","to":"sous","ticket":null,"outcome":"done","first_seen":-1}]}),
        ] {
            assert!(check_metadata(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn metadata_check_wants_its_exact_top_level_fields_not_just_their_count() {
        // Six fields, as many as the metadata view has, but two stray ones in place of kitchen_id and sous.
        let stray = json!({"version":2,"metadata":METADATA,"agents":[],"tickets":[],"reports":[],"text":"SECRET","notes":"SECRET"});
        assert!(check_metadata(&stray).is_err());
    }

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
            },
            Request::Status {
                full: true,
                metadata: false,
            },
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
