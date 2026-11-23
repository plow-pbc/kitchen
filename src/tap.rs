//! Program status that a pane's program prints as OSC 7501 escapes, as agy does: the filter
//! that keeps those escapes from the pane's raw output, the file it writes, and the strict
//! parse of each record.
//!
//! The record grammar is undocumented. It is pinned to what agy 1.5.14 prints
//! (`tests/agy-1.5.14/osc7501.bin`):
//! `state=<state>[:kind=<kind>]:app=antigravity[:msg=<base64>]`. Anything else is
//! incompatible rather than read as a guess.
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    fmt,
    fs::{File, OpenOptions},
    io::{ErrorKind, Read, Seek, SeekFrom, Write},
    path::Path,
};

/// The launch variable that makes agy print OSC 7501 even though its terminal probe fails under
/// tmux. A launch that sets it gets a status tap on its pane.
pub const OSC_ENV: &str = "AGY_CLI_OSC7501";

const START: &[u8] = b"\x1b]7501;";
const BEL: u8 = 0x07;
const ESC: u8 = 0x1b;
/// The longest payload the filter buffers while waiting for its terminator. agy's longest
/// messages are a few hundred bytes of base64.
const MAX_PAYLOAD: usize = 1 << 20;
/// The tap file line for a sequence the filter could not frame. Every other line is a JSON
/// string holding one payload.
const UNFRAMED: &str = "null";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Idle,
    Working,
    Done,
    Blocked,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Permission,
    Question,
    Auth,
}

/// One status record, in the shape of Rex's `program_status` record so a Rex host can produce
/// the same values.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgramStatus {
    pub state: State,
    pub kind: Option<Kind>,
    /// The decoded message.
    pub msg: Option<String>,
    pub app: String,
}

/// The records a tap file holds after some byte offset, and the offset to read from next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tap {
    pub records: Vec<ProgramStatus>,
    pub offset: u64,
}

/// Why a tap can't be trusted. Callers find it with `anyhow::Error::downcast_ref`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TapError {
    /// The filter stopped, or its file is gone or shorter than an offset already read.
    Lost,
    /// A record outside the pinned grammar, quoted as captured.
    Incompatible(String),
}
impl fmt::Display for TapError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::Lost => write!(f, "status tap lost"),
            Self::Incompatible(record) => write!(f, "status tap incompatible: {record}"),
        }
    }
}
impl std::error::Error for TapError {}

/// Parses one OSC 7501 payload, the text between `ESC ] 7501 ;` and its terminator.
pub fn parse(payload: &str) -> Result<ProgramStatus, TapError> {
    let bad = || TapError::Incompatible(payload.to_owned());
    let mut fields = payload.split(':');
    let state = match fields.next().and_then(|f| f.strip_prefix("state=")) {
        Some("idle") => State::Idle,
        Some("working") => State::Working,
        Some("done") => State::Done,
        Some("blocked") => State::Blocked,
        Some("error") => State::Error,
        _ => return Err(bad()),
    };
    let mut field = fields.next();
    let kind = match field.and_then(|f| f.strip_prefix("kind=")) {
        Some(kind) => {
            field = fields.next();
            Some(match kind {
                "permission" => Kind::Permission,
                "question" => Kind::Question,
                "auth" => Kind::Auth,
                _ => return Err(bad()),
            })
        }
        None => None,
    };
    // agy names a kind on every blocked record and on no other.
    if kind.is_some() != (state == State::Blocked) || field != Some("app=antigravity") {
        return Err(bad());
    }
    let msg = match fields.next() {
        Some(field) => {
            let encoded = field.strip_prefix("msg=").ok_or_else(bad)?;
            let bytes = data_encoding::BASE64
                .decode(encoded.as_bytes())
                .map_err(|_| bad())?;
            Some(String::from_utf8(bytes).map_err(|_| bad())?)
        }
        None => None,
    };
    if fields.next().is_some() {
        return Err(bad());
    }
    Ok(ProgramStatus {
        state,
        kind,
        msg,
        app: "antigravity".into(),
    })
}

/// Reads the complete records written after byte `from`. A record still being written is left
/// for the next read.
pub fn read(path: &Path, from: u64) -> Result<Tap> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Err(TapError::Lost.into()),
        Err(e) => return Err(e).with_context(|| format!("cannot read {}", path.display())),
    };
    if file.metadata()?.len() < from {
        return Err(TapError::Lost.into());
    }
    file.seek(SeekFrom::Start(from))?;
    let mut data = Vec::new();
    file.read_to_end(&mut data)?;
    let complete = data.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
    let mut records = Vec::new();
    for line in data[..complete]
        .split(|&b| b == b'\n')
        .filter(|l| !l.is_empty())
    {
        let text = String::from_utf8_lossy(line);
        let Ok(payload) = serde_json::from_str::<String>(&text) else {
            return Err(TapError::Incompatible(text.into_owned()).into());
        };
        records.push(parse(&payload)?);
    }
    Ok(Tap {
        records,
        offset: from + complete as u64,
    })
}

/// Picks OSC 7501 payloads out of a byte stream that arrives in arbitrary pieces.
#[derive(Default)]
struct Scanner {
    pending: Vec<u8>,
}
impl Scanner {
    /// Returns a tap file line for each sequence completed by `input`.
    fn feed(&mut self, input: &[u8]) -> Vec<String> {
        self.pending.extend_from_slice(input);
        let mut lines = Vec::new();
        while let Some(start) = find(&self.pending, START) {
            let body = start + START.len();
            let rest = &self.pending[body..];
            // BEL or `ESC \` ends a sequence; an ESC followed by anything else aborts it.
            let Some(end) = rest
                .iter()
                .position(|&b| b == BEL || b == ESC)
                .filter(|&end| rest[end] == BEL || end + 1 < rest.len())
            else {
                if rest.len() > MAX_PAYLOAD {
                    lines.push(UNFRAMED.into());
                    self.pending.clear();
                } else {
                    self.pending.drain(..start);
                }
                return lines;
            };
            let st = rest[end] == ESC && rest[end + 1] == b'\\';
            lines.push(if rest[end] == BEL || st {
                serde_json::to_string(&String::from_utf8_lossy(&rest[..end])).expect("a string")
            } else {
                UNFRAMED.into()
            });
            self.pending.drain(..body + end + 1 + usize::from(st));
        }
        // Keep a tail that could be the first bytes of a sequence split across reads.
        let keep = self.pending.len().min(START.len() - 1);
        self.pending.drain(..self.pending.len() - keep);
        lines
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// The hidden `kitchen pane-status FILE` filter that `pipe-pane` feeds a pane's output to. It
/// appends one line per OSC 7501 sequence and exits on any error, which tmux shows as a closed
/// pipe.
pub fn filter(path: &Path) -> Result<()> {
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    let mut scanner = Scanner::default();
    let mut input = std::io::stdin().lock();
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let count = match input.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(count) => count,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        };
        for line in scanner.feed(&buffer[..count]) {
            file.write_all(format!("{line}\n").as_bytes())?;
        }
    }
}

/// Creates an empty tap file, replacing any left from an earlier pane.
pub fn create(path: &Path) -> Result<()> {
    File::create(path).with_context(|| format!("cannot create {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const FIXTURE: &[u8] = include_bytes!("../tests/agy-1.5.14/osc7501.bin");

    fn status(state: State, kind: Option<Kind>, msg: Option<&str>) -> ProgramStatus {
        ProgramStatus {
            state,
            kind,
            msg: msg.map(String::from),
            app: "antigravity".into(),
        }
    }

    #[test]
    fn parses_every_state_and_kind_agy_prints() {
        use {Kind::*, State::*};
        for (payload, expected) in [
            ("state=idle:app=antigravity", status(Idle, None, None)),
            ("state=working:app=antigravity", status(Working, None, None)),
            (
                "state=done:app=antigravity:msg=UE9ORw==",
                status(Done, None, Some("PONG")),
            ),
            (
                "state=done:app=antigravity:msg=",
                status(Done, None, Some("")),
            ),
            (
                "state=idle:app=antigravity:msg=SGk=",
                status(Idle, None, Some("Hi")),
            ),
            (
                "state=error:app=antigravity:msg=SGk=",
                status(Error, None, Some("Hi")),
            ),
            (
                "state=blocked:kind=permission:app=antigravity",
                status(Blocked, Some(Permission), None),
            ),
            (
                "state=blocked:kind=question:app=antigravity",
                status(Blocked, Some(Question), None),
            ),
            (
                "state=blocked:kind=auth:app=antigravity:msg=SGk=",
                status(Blocked, Some(Auth), Some("Hi")),
            ),
        ] {
            assert_eq!(parse(payload), Ok(expected), "{payload}");
        }
    }

    #[test]
    fn refuses_anything_outside_the_pinned_grammar() {
        for payload in [
            "state=sleeping:app=antigravity",
            "state=Idle:app=antigravity",
            "state=idle",
            "state=idle:app=other",
            "app=antigravity:state=idle",
            "state=blocked:kind=sudo:app=antigravity",
            "state=blocked:app=antigravity",
            "state=done:kind=permission:app=antigravity",
            "state=done:app=antigravity:msg=UE9ORw",
            "state=done:app=antigravity:msg=UE9ORx==",
            "state=done:app=antigravity:msg=UE9ORw==:extra=1",
            "state=done:app=antigravity:progress=50",
            "state=done:app=antigravity:msg=/w==",
            "",
        ] {
            assert_eq!(
                parse(payload),
                Err(TapError::Incompatible(payload.into())),
                "{payload}"
            );
        }
    }

    #[test]
    fn reads_the_agy_capture_split_anywhere_among_other_output() {
        let noise = b"\x1b[?2026h\x1b]11;?\x07plain text \x1b]0;title\x1b\\ \x1b]750;x\x07";
        let mut stream = Vec::new();
        for sequence in FIXTURE.split_inclusive(|&b| b == BEL) {
            stream.extend_from_slice(noise);
            stream.extend_from_slice(sequence);
        }
        stream.extend_from_slice(b"\x1b]7501;state=idle:app=antigravity\x1b\\");
        let dir = tempfile::tempdir().unwrap();
        for size in [1, 2, 7, 64, stream.len()] {
            let path = dir.path().join(format!("status-{size}.jsonl"));
            let mut scanner = Scanner::default();
            let lines: Vec<_> = stream.chunks(size).flat_map(|c| scanner.feed(c)).collect();
            fs::write(
                &path,
                lines.iter().map(|l| format!("{l}\n")).collect::<String>(),
            )
            .unwrap();
            let records = read(&path, 0).unwrap().records;
            assert_eq!(records.len(), 41, "pieces of {size} bytes");
            assert_eq!(
                records[0],
                status(State::Blocked, Some(Kind::Auth), Some("Sign in required"))
            );
            assert_eq!(records[40], status(State::Idle, None, None));
            assert!(
                records
                    .iter()
                    .any(|r| r.msg.as_deref() == Some("Approve McpTool: kitchenB/echo"))
            );
            assert!(records.iter().any(|r| {
                r.state == State::Error
                    && r.msg
                        .as_deref()
                        .is_some_and(|m| m.ends_with("existing co…"))
            }));
        }
    }

    #[test]
    fn reads_complete_lines_after_an_offset() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("status.jsonl");
        let error = |from| {
            read(&path, from)
                .unwrap_err()
                .downcast::<TapError>()
                .unwrap()
        };
        assert_eq!(error(0), TapError::Lost);
        let idle = r#""state=idle:app=antigravity""#;
        fs::write(&path, format!("{idle}\n{idle}\n\"sta")).unwrap();
        let tap = read(&path, 0).unwrap();
        assert_eq!(
            tap.records,
            [
                status(State::Idle, None, None),
                status(State::Idle, None, None)
            ]
        );
        assert_eq!(tap.offset, 2 * idle.len() as u64 + 2);
        assert_eq!(
            read(&path, tap.offset).unwrap(),
            Tap {
                records: vec![],
                offset: tap.offset
            }
        );
        assert_eq!(error(tap.offset + 100), TapError::Lost);
        fs::write(
            &path,
            format!("{idle}\n\"state=sleeping:app=antigravity\"\n"),
        )
        .unwrap();
        assert_eq!(
            error(0),
            TapError::Incompatible("state=sleeping:app=antigravity".into())
        );
        // An aborted sequence, then one too long to buffer.
        let mut scanner = Scanner::default();
        let mut long = START.to_vec();
        long.resize(START.len() + MAX_PAYLOAD + 1, b'A');
        let lines = [
            scanner.feed(b"\x1b]7501;state=idle\x1b[2J"),
            scanner.feed(&long),
        ]
        .concat();
        assert_eq!(lines, [UNFRAMED, UNFRAMED]);
        assert!(scanner.pending.is_empty());
        fs::write(&path, format!("{UNFRAMED}\n")).unwrap();
        assert_eq!(error(0), TapError::Incompatible(UNFRAMED.into()));
    }
}
