//! `.kitchen.json` in the kitchen folder: extra Claude configuration for the sous and for the
//! cooks, and Codex configuration for Codex cooks, layered on what each CLI already gives the
//! folder. Without the file kitchen adds nothing about an agent's tools.

use anyhow::{Context, Result, anyhow};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::path::PathBuf;

pub const FILE: &str = ".kitchen.json";

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct File {
    sous: Role,
    cooks: Role,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Role {
    claude: Block,
    codex: Codex,
}

/// A Claude block: `settings` is Claude's own settings format.
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Block {
    pub settings: Map<String, Value>,
    /// Folders relative to the kitchen folder, each one plugin loaded without installing it.
    pub plugin_dirs: Vec<PathBuf>,
    /// Servers in the `.mcp.json` server format.
    pub mcp_servers: Map<String, Value>,
}

/// A Codex block: `config` is Codex's own config, sent with each of a cook's threads.
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Codex {
    pub config: Map<String, Value>,
    /// Servers in the `.mcp.json` server format.
    pub mcp_servers: Map<String, Value>,
    /// Variables for the cook's commands.
    pub env: Map<String, Value>,
}

/// The file in the kitchen's config folder, `Project::config_folder`.
pub fn read(folder: &std::path::Path) -> Result<File> {
    let path = folder.join(FILE);
    match std::fs::read_to_string(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(File::default()),
        Err(e) => Err(e).with_context(|| path.display().to_string()),
        // A type error quotes the rejected value, which may be a secret, so only its place is given.
        Ok(text) => serde_json::from_str(&text).map_err(|e| match e.classify() {
            serde_json::error::Category::Data => anyhow!(
                "{}: invalid type or shape at line {} column {}",
                path.display(),
                e.line(),
                e.column()
            ),
            _ => anyhow!("{}: {e}", path.display()),
        }),
    }
}

impl File {
    /// The Claude block for the sous or for a cook.
    pub fn claude(&self, sous: bool) -> &Block {
        if sous {
            &self.sous.claude
        } else {
            &self.cooks.claude
        }
    }

    /// The Codex block for cooks.
    pub fn codex(self) -> Codex {
        self.cooks.codex
    }
}

/// Lays `top` over `base`: objects merge key by key, lists keep the entries of both, and any
/// other value in `top` wins.
pub fn merge(base: &mut Value, top: Value) {
    match (base, top) {
        (Value::Object(base), Value::Object(top)) => {
            for (key, value) in top {
                merge(base.entry(key).or_insert(Value::Null), value);
            }
        }
        (Value::Array(base), Value::Array(top)) => {
            for value in top {
                if !base.contains(&value) {
                    base.push(value);
                }
            }
        }
        (base, top) => *base = top,
    }
}
