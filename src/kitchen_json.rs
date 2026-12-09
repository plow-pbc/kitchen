//! `.kitchen.json` in the kitchen folder: extra Claude configuration for the sous and for the
//! cooks, and agy configuration for the cooks, layered on what each CLI already gives the folder
//! for one launch. Without the file kitchen adds nothing about an agent's tools.

use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};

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
    agy: Block,
}

/// A Claude or agy block: `settings` is that CLI's own settings format.
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Block {
    pub settings: Map<String, Value>,
    /// Folders relative to the kitchen folder, each one plugin loaded without installing it.
    pub plugin_dirs: Vec<PathBuf>,
    /// Servers in the `.mcp.json` server format.
    pub mcp_servers: Map<String, Value>,
}

/// The file in the kitchen's config folder, `Project::config_folder`.
pub fn read(folder: &Path) -> Result<File> {
    parse(&folder.join(FILE))
}

/// `kitchen.json` in the kitchen root: settings for every kitchen, read when the sous launches.
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Global {
    pub review: Review,
}

/// Who reviews each chunk: `reviewer` cooks, or the knightwatch CLI run by the sous.
#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Review {
    #[default]
    Cooks,
    Knightwatch,
}

pub fn read_global(root: &Path) -> Result<Global> {
    parse(&root.join("kitchen.json"))
}

/// A missing file is the default.
fn parse<T: Default + DeserializeOwned>(path: &Path) -> Result<T> {
    match std::fs::read_to_string(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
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

impl Block {
    /// Writes the block's servers to `path` as an `.mcp.json`-shaped file, if it has any.
    pub fn write_mcp_config(&self, path: PathBuf) -> Result<Option<PathBuf>> {
        if self.mcp_servers.is_empty() {
            return Ok(None);
        }
        let config = serde_json::json!({"mcpServers": self.mcp_servers});
        std::fs::write(&path, serde_json::to_vec_pretty(&config)?)?;
        Ok(Some(path))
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

    /// The agy block for a cook.
    pub fn agy(&self) -> &Block {
        &self.cooks.agy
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
