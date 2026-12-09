//! `.kitchen.json` in the kitchen folder: extra Claude configuration for the sous and for the
//! cooks, layered on what Claude already gives the folder for one launch. Without the file
//! kitchen adds nothing about an agent's tools.

use anyhow::{Context, Result};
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

/// The file for the kitchen at `home`. A worktree kitchen reads its source checkout's, as it does
/// `.kitchen/config.toml`, so a file kept out of git still reaches it.
pub fn for_kitchen(home: &std::path::Path) -> Result<File> {
    let project = crate::project::read(home)?;
    let folder = project.source.unwrap_or(project.cwd);
    let path = folder.join(FILE);
    let mut file: File = match std::fs::read_to_string(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(File::default()),
        text => serde_json::from_str(&text?).with_context(|| path.display().to_string())?,
    };
    for block in [&mut file.sous.claude, &mut file.cooks.claude] {
        for dir in &mut block.plugin_dirs {
            *dir = folder.join(&*dir);
        }
    }
    Ok(file)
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
