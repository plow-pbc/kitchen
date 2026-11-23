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

/// One line of the tap file. A payload the filter could not frame is written as some other
/// line, which `read` reports as incompatible.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Line {
    osc: String,
}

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
            Some(String::from_utf8(decode_base64(encoded).ok_or_else(bad)?).map_err(|_| bad())?)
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

/// Standard padded base64, the only form agy writes.
fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let bytes = text.as_bytes();
    if !bytes.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    for (index, chunk) in bytes.chunks(4).enumerate() {
        let last = index + 1 == bytes.len() / 4;
        let pad = chunk.iter().rev().take_while(|&&b| b == b'=').count();
        if pad > 2 || (pad > 0 && !last) {
            return None;
        }
        let mut value = 0u32;
        for &byte in &chunk[..4 - pad] {
            let digit = match byte {
                b'A'..=b'Z' => byte - b'A',
                b'a'..=b'z' => byte - b'a' + 26,
                b'0'..=b'9' => byte - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                _ => return None,
            };
            value = value << 6 | u32::from(digit);
        }
        value <<= 6 * pad;
        out.extend_from_slice(&value.to_be_bytes()[1..4 - pad]);
    }
    Some(out)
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
    for line in data[..complete].split(|&b| b == b'\n') {
        if line.is_empty() {
            continue;
        }
        let text = String::from_utf8_lossy(line);
        let Ok(Line { osc }) = serde_json::from_str(&text) else {
            return Err(TapError::Incompatible(text.into_owned()).into());
        };
        records.push(parse(&osc)?);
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
        loop {
            let Some(start) = find(&self.pending, START) else {
                // Keep a tail that could be the first bytes of a sequence split across reads.
                let keep = self.pending.len().min(START.len() - 1);
                self.pending.drain(..self.pending.len() - keep);
                break;
            };
            let body = start + START.len();
            let rest = &self.pending[body..];
            match rest.iter().position(|&b| b == BEL || b == ESC) {
                // An ESC ends the sequence: as the string terminator `ESC \`, or by aborting it.
                Some(end) if rest[end] == BEL || rest.get(end + 1).is_some() => {
                    let payload = String::from_utf8_lossy(&rest[..end]).into_owned();
                    let terminated = rest[end] == BEL || rest[end + 1] == b'\\';
                    lines.push(if terminated {
                        serde_json::to_string(&Line { osc: payload }).expect("a string serializes")
                    } else {
                        serde_json::json!({ "unterminated": payload }).to_string()
                    });
                    let consumed = body + end + if terminated && rest[end] == ESC { 2 } else { 1 };
                    self.pending.drain(..consumed);
                }
                _ if rest.len() > MAX_PAYLOAD => {
                    lines.push(serde_json::json!({ "overflow": rest.len() }).to_string());
                    self.pending.clear();
                    break;
                }
                _ => {
                    self.pending.drain(..start);
                    break;
                }
            }
        }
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

    fn payloads(lines: &[String]) -> Vec<Result<ProgramStatus, TapError>> {
        lines
            .iter()
            .map(|line| {
                let Line { osc } = serde_json::from_str(line).expect("a framed payload");
                parse(&osc)
            })
            .collect()
    }

    #[test]
    fn parses_every_state_and_kind_agy_prints() {
        let cases = [
            (
                "state=idle:app=antigravity",
                status(State::Idle, None, None),
            ),
            (
                "state=working:app=antigravity",
                status(State::Working, None, None),
            ),
            (
                "state=done:app=antigravity:msg=UE9ORw==",
                status(State::Done, None, Some("PONG")),
            ),
            (
                "state=blocked:kind=permission:app=antigravity:msg=QXBwcm92ZSBCYXNoOiB0b3VjaCBwZXJtLXByb2JlLnR4dA==",
                status(
                    State::Blocked,
                    Some(Kind::Permission),
                    Some("Approve Bash: touch perm-probe.txt"),
                ),
            ),
            (
                "state=blocked:kind=question:app=antigravity",
                status(State::Blocked, Some(Kind::Question), None),
            ),
            (
                "state=blocked:kind=auth:app=antigravity:msg=U2lnbiBpbiByZXF1aXJlZA==",
                status(State::Blocked, Some(Kind::Auth), Some("Sign in required")),
            ),
            (
                "state=error:app=antigravity:msg=YWdlbnQgZXhlY3V0b3IgZXJyb3I=",
                status(State::Error, None, Some("agent executor error")),
            ),
            (
                "state=done:app=antigravity:msg=",
                status(State::Done, None, Some("")),
            ),
            (
                "state=idle:app=antigravity:msg=SW50ZXJydXB0ZWQ=",
                status(State::Idle, None, Some("Interrupted")),
            ),
        ];
        for (payload, expected) in cases {
            assert_eq!(parse(payload), Ok(expected), "{payload}");
        }
    }

    #[test]
    fn refuses_anything_outside_the_pinned_grammar() {
        for payload in [
            "state=sleeping:app=antigravity",
            "state=Idle:app=antigravity",
            "state=:app=antigravity",
            "state=idle",
            "state=idle:app=other",
            "app=antigravity:state=idle",
            "state=blocked:kind=sudo:app=antigravity",
            "state=blocked:app=antigravity",
            "state=done:kind=permission:app=antigravity",
            "state=done:app=antigravity:msg=UE9ORw",
            "state=done:app=antigravity:msg=UE9O=w==",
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
    fn reads_every_record_in_the_agy_capture() {
        let mut scanner = Scanner::default();
        let records: Vec<_> = payloads(&scanner.feed(FIXTURE))
            .into_iter()
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(records.len(), 40);
        for state in [
            State::Idle,
            State::Working,
            State::Done,
            State::Blocked,
            State::Error,
        ] {
            assert!(records.iter().any(|r| r.state == state), "{state:?}");
        }
        assert_eq!(
            records[0],
            status(State::Blocked, Some(Kind::Auth), Some("Sign in required"))
        );
        assert!(records.iter().any(|r| r.kind == Some(Kind::Permission)
            && r.msg.as_deref() == Some("Approve McpTool: kitchenB/echo")));
        assert!(records.iter().any(|r| {
            r.state == State::Error
                && r.msg
                    .as_deref()
                    .is_some_and(|m| m.ends_with("existing co…"))
        }));
    }

    #[test]
    fn frames_sequences_split_at_every_byte_among_other_output() {
        let noise = b"\x1b[?2026h\x1b]11;?\x07plain text \x1b]0;title\x1b\\ \x1b]750;x\x07";
        let mut stream = Vec::new();
        for sequence in FIXTURE.split_inclusive(|&b| b == BEL) {
            stream.extend_from_slice(noise);
            stream.extend_from_slice(sequence);
        }
        stream.extend_from_slice(b"\x1b]7501;state=idle:app=antigravity\x1b\\");
        let mut whole = Scanner::default();
        let expected = whole.feed(&stream);
        assert_eq!(expected.len(), 41);
        assert!(payloads(&expected).iter().all(Result::is_ok));
        for size in [1, 2, 3, 7, 13, 64] {
            let mut scanner = Scanner::default();
            let lines: Vec<_> = stream.chunks(size).flat_map(|c| scanner.feed(c)).collect();
            assert_eq!(lines, expected, "pieces of {size} bytes");
        }
    }

    #[test]
    fn unframed_sequences_become_incompatible_lines() {
        let mut scanner = Scanner::default();
        let lines = scanner.feed(b"\x1b]7501;state=idle\x1b[2J");
        assert_eq!(lines, [r#"{"unterminated":"state=idle"}"#]);
        let mut scanner = Scanner::default();
        let mut long = START.to_vec();
        long.resize(START.len() + MAX_PAYLOAD + 1, b'A');
        assert_eq!(scanner.feed(&long).len(), 1);
        assert!(scanner.pending.is_empty());
    }

    #[test]
    fn reads_complete_lines_after_an_offset() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("status.jsonl");
        assert_eq!(
            read(&path, 0).unwrap_err().downcast_ref(),
            Some(&TapError::Lost)
        );
        create(&path).unwrap();
        let idle = r#"{"osc":"state=idle:app=antigravity"}"#;
        let working = r#"{"osc":"state=working:app=antigravity"}"#;
        fs::write(&path, format!("{idle}\n{working}\n{{\"osc\":\"sta")).unwrap();
        let tap = read(&path, 0).unwrap();
        assert_eq!(
            tap.records,
            [
                status(State::Idle, None, None),
                status(State::Working, None, None)
            ]
        );
        assert_eq!(tap.offset, (idle.len() + working.len() + 2) as u64);
        let again = read(&path, tap.offset).unwrap();
        assert_eq!((again.records.len(), again.offset), (0, tap.offset));
        assert_eq!(
            read(&path, tap.offset + 100).unwrap_err().downcast_ref(),
            Some(&TapError::Lost)
        );
        let unknown = r#"{"osc":"state=sleeping:app=antigravity"}"#;
        fs::write(&path, format!("{idle}\n{unknown}\n")).unwrap();
        assert_eq!(
            read(&path, 0).unwrap_err().downcast_ref(),
            Some(&TapError::Incompatible(
                "state=sleeping:app=antigravity".into()
            ))
        );
        fs::write(&path, "{\"overflow\":1048577}\n").unwrap();
        assert!(matches!(
            read(&path, 0).unwrap_err().downcast_ref(),
            Some(TapError::Incompatible(_))
        ));
    }
}
