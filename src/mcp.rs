//! `.mcp.kitchen.json`: the kitchen folder's MCP servers for its Claude agents, in `.mcp.json`
//! format plus a `kitchen` level on each server and one for claude.ai connectors.

use anyhow::{Result, anyhow};
use serde_json::{Map, Value, json};
use std::path::Path;

pub const FILE: &str = ".mcp.kitchen.json";
/// The grant name for claude.ai connectors at the `request` level.
pub const CONNECTORS: &str = "connectors";

pub struct Catalog {
    /// Each server's level (`None` for every cook) and its entry without the `kitchen` key.
    servers: Vec<(String, Option<String>, Value)>,
    connectors: String,
}

/// Reads the catalog in `folder`; without the file there are no servers and connectors are off.
pub fn read(folder: &Path) -> Result<Catalog> {
    let path = folder.join(FILE);
    let text = match std::fs::read_to_string(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok("{}".into()),
        text => text,
    };
    text.map_err(|e| e.to_string())
        .and_then(|t| serde_json::from_str(&t).map_err(|e| e.to_string()))
        .and_then(|v: Value| parse(&v))
        .map_err(|e| anyhow!("{}: {e}. Fix that file, then try again.", path.display()))
}

fn level(value: &Value, allowed: &[&str], what: &str) -> Result<Option<String>, String> {
    match value {
        Value::Null => Ok(None),
        Value::String(s) if allowed.contains(&s.as_str()) => Ok(Some(s.clone())),
        other => Err(format!(
            "{what} has kitchen level {other}; use one of {allowed:?}"
        )),
    }
}

fn parse(file: &Value) -> Result<Catalog, String> {
    let servers = match &file["mcpServers"] {
        Value::Null => Map::new(),
        Value::Object(map) => map.clone(),
        _ => return Err("mcpServers isn't a list of named servers".into()),
    };
    let servers = servers.into_iter().map(|(name, mut entry)| {
        if name == CONNECTORS {
            return Err(format!(
                "server name {CONNECTORS} is reserved for claude.ai connectors"
            ));
        }
        let fields = entry
            .as_object_mut()
            .ok_or(format!("server {name} isn't an object"))?;
        let kitchen = fields.remove("kitchen").unwrap_or(Value::Null);
        let level = level(
            &kitchen,
            &["request", "sous", "off"],
            &format!("server {name}"),
        )?;
        Ok((name, level, entry))
    });
    let kitchen = match &file["kitchen"] {
        Value::Null | Value::Object(_) => &file["kitchen"]["connectors"],
        other => return Err(format!("kitchen is {other}, not an object")),
    };
    Ok(Catalog {
        servers: servers.collect::<Result<_, String>>()?,
        connectors: level(
            kitchen,
            &["off", "sous", "everyone", "request"],
            "connectors",
        )?
        .unwrap_or_else(|| "off".into()),
    })
}

impl Catalog {
    /// Why `name` can't be granted to a cook at hire, if it can't.
    pub fn refuse_grant(&self, name: &str) -> Option<String> {
        if name == CONNECTORS {
            let level = &self.connectors;
            return (level != "request").then(|| {
                format!("connectors are at level \"{level}\" in {FILE}, not \"request\"")
            });
        }
        match self
            .servers
            .iter()
            .find(|s| s.0 == name)
            .map(|s| s.1.as_deref())
        {
            None => Some(format!("{FILE} has no server {name}")),
            Some(Some("request")) => None,
            Some(Some("sous")) => Some(format!("server {name} is for the sous only in {FILE}")),
            Some(Some(_)) => Some(format!("server {name} is off in {FILE}")),
            Some(None) => Some(format!("every cook already gets server {name}")),
        }
    }
    /// Returns the servers an agent gets: the sous every one not `off`, a cook the default ones
    /// and its grants still on request. Into `settings` it denies the file's other servers by
    /// name, so a copy registered elsewhere stays off too, and disables connectors it doesn't get.
    pub fn apply(&self, sous: bool, grants: &[String], settings: &mut Value) -> Map<String, Value> {
        let granted = |n: &str| grants.iter().any(|g| g == n) && self.refuse_grant(n).is_none();
        let (mut given, mut denied) = (Map::new(), vec![]);
        for (name, level, entry) in &self.servers {
            match level.as_deref() {
                None => given.insert(name.clone(), entry.clone()),
                Some("request") if sous || granted(name) => {
                    given.insert(name.clone(), entry.clone())
                }
                Some("sous") if sous => given.insert(name.clone(), entry.clone()),
                _ => {
                    denied.push(json!({ "serverName": name }));
                    None
                }
            };
        }
        if !denied.is_empty() {
            settings["deniedMcpServers"] = json!(denied);
        }
        let connectors = match self.connectors.as_str() {
            "everyone" => true,
            "sous" => sous,
            "request" => !sous && granted(CONNECTORS),
            _ => false,
        };
        if !connectors {
            settings["disableClaudeAiConnectors"] = json!(true);
        }
        given
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connectors_follow_their_level() {
        for (level, sous, cook, granted) in [
            (json!(null), false, false, false),
            (json!("off"), false, false, false),
            (json!("sous"), true, false, false),
            (json!("everyone"), true, true, true),
            (json!("request"), false, false, true),
        ] {
            let catalog = parse(&json!({"kitchen": {"connectors": level}})).unwrap();
            let gets = |sous, grants: &[String]| {
                let mut settings = json!({});
                catalog.apply(sous, grants, &mut settings);
                settings.get("disableClaudeAiConnectors").is_none()
            };
            let got = [
                gets(true, &[]),
                gets(false, &[]),
                gets(false, &[CONNECTORS.into()]),
            ];
            assert_eq!(got, [sous, cook, granted], "{level}");
        }
    }

    #[test]
    fn a_grant_never_hands_a_cook_a_sous_server() {
        let servers = vec![(CONNECTORS.into(), Some("sous".into()), json!({}))];
        let catalog = Catalog {
            servers,
            connectors: "request".into(),
        };
        assert!(
            catalog
                .apply(false, &[CONNECTORS.into()], &mut json!({}))
                .is_empty()
        );
    }

    #[test]
    fn a_bad_file_names_itself_and_the_problem() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read(dir.path()).unwrap().servers.is_empty());
        for (text, problem) in [
            ("{", "EOF while parsing"),
            (
                r#"{"mcpServers":[]}"#,
                "mcpServers isn't a list of named servers",
            ),
            (r#"{"mcpServers":{"a":1}}"#, "server a isn't an object"),
            (
                r#"{"mcpServers":{"connectors":{}}}"#,
                "server name connectors is reserved",
            ),
            (
                r#"{"mcpServers":{"a":{"kitchen":"maybe"}}}"#,
                "server a has kitchen level \"maybe\"",
            ),
            (
                r#"{"kitchen":"sous"}"#,
                "kitchen is \"sous\", not an object",
            ),
            (
                r#"{"kitchen":{"connectors":"all"}}"#,
                "connectors has kitchen level \"all\"",
            ),
        ] {
            std::fs::write(dir.path().join(FILE), text).unwrap();
            let error = format!("{:#}", read(dir.path()).err().unwrap());
            let path = dir.path().join(FILE);
            assert!(
                error.starts_with(&format!("{}: {problem}", path.display())),
                "{error}"
            );
        }
    }
}
