//! `.kitchen.json` in the kitchen folder, over `kitchen.json` in the kitchen root: extra Claude
//! configuration for the sous and for the cooks, and agy and Codex configuration for the cooks,
//! layered on what each CLI already gives the folder. Without either file kitchen adds nothing
//! about an agent's tools.

use anyhow::{Context, Result, anyhow};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};

pub const FILE: &str = ".kitchen.json";
/// The file in the kitchen root that every kitchen's agents get, under their folder's own.
pub const GLOBAL: &str = "kitchen.json";

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct File {
    sous: Role,
    pub cooks: Role,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Role {
    claude: Block,
    agy: Block,
    pub codex: Codex,
}

/// A Claude or agy block: `settings` is that CLI's own settings format.
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Block {
    pub settings: Map<String, Value>,
    /// Folders, each one plugin loaded without installing it: relative to the file's folder as
    /// written, absolute once read.
    pub plugin_dirs: Vec<PathBuf>,
    /// Servers in the `.mcp.json` server format.
    pub mcp_servers: Map<String, Value>,
}

/// A Codex block: Codex's own `config`, `.mcp.json`-format servers, and command variables.
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Codex {
    pub config: Map<String, Value>,
    pub mcp_servers: Map<String, Value>,
    pub env: std::collections::BTreeMap<String, String>,
}

/// The global file and the kitchen folder's file, as `(global, folder)` paths.
pub fn paths(home: &Path) -> Result<(PathBuf, PathBuf)> {
    let root = crate::project::kitchen_root(home).context("invalid kitchen home")?;
    let project = crate::project::read(home)?;
    Ok((root.join(GLOBAL), project.config_folder().join(FILE)))
}

/// The kitchen folder's file laid over the global one: settings and Codex config merge, plugin
/// folders add up, and a server named in both files is the folder's alone.
pub fn read(home: &Path) -> Result<File> {
    let (global, folder) = paths(home)?;
    let mut file = load(&global)?;
    file.layer(load(&folder)?);
    Ok(file)
}

fn load(path: &Path) -> Result<File> {
    let mut file: File = match std::fs::read_to_string(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(File::default()),
        Err(e) => return Err(e).with_context(|| path.display().to_string()),
        // A type error quotes the rejected value, which may be a secret, so only its place is given.
        Ok(text) => serde_json::from_str(&text).map_err(|e| match e.classify() {
            serde_json::error::Category::Data => anyhow!(
                "{}: invalid type or shape at line {} column {}",
                path.display(),
                e.line(),
                e.column()
            ),
            _ => anyhow!("{}: {e}", path.display()),
        })?,
    };
    let folder = path.parent().context("kitchen.json has no folder")?;
    for block in [
        &mut file.sous.claude,
        &mut file.sous.agy,
        &mut file.cooks.claude,
        &mut file.cooks.agy,
    ] {
        for dir in &mut block.plugin_dirs {
            *dir = folder.join(&*dir);
        }
    }
    Ok(file)
}

/// Lays `top`'s keys over `base`'s with `merge`.
fn merge_map(base: &mut Map<String, Value>, top: Map<String, Value>) {
    for (key, value) in top {
        merge(base.entry(key).or_insert(Value::Null), value);
    }
}

impl File {
    fn layer(&mut self, top: File) {
        for (base, top) in [(&mut self.sous, top.sous), (&mut self.cooks, top.cooks)] {
            base.claude.layer(top.claude);
            base.agy.layer(top.agy);
            let (codex, top) = (&mut base.codex, top.codex);
            // A server the folder defines, in `mcpServers` or in raw `config` under either of
            // Codex's spellings, replaces the global one whole: none of its fields, such as
            // credential headers, carry over.
            let mut ours = servers(&top.config);
            ours.extend(top.mcp_servers.keys().cloned());
            codex.mcp_servers.retain(|name, _| !ours.contains(name));
            codex.config.retain(|key, _| {
                let name = key
                    .strip_prefix("mcp_servers.")
                    .and_then(|k| k.split('.').next());
                !name.is_some_and(|name| ours.contains(name))
            });
            if let Some(Value::Object(nested)) = codex.config.get_mut("mcp_servers") {
                nested.retain(|name, _| !ours.contains(name));
            }
            merge_map(&mut codex.config, top.config);
            codex.mcp_servers.extend(top.mcp_servers);
            codex.env.extend(top.env);
        }
    }
}

/// The Codex MCP servers raw `config` names, as `mcp_servers.NAME...` keys or under `mcp_servers`.
fn servers(config: &Map<String, Value>) -> std::collections::BTreeSet<String> {
    let mut names = std::collections::BTreeSet::new();
    for (key, value) in config {
        if let Some(name) = key.strip_prefix("mcp_servers.") {
            names.insert(name.split('.').next().unwrap_or(name).to_owned());
        } else if let ("mcp_servers", Value::Object(nested)) = (key.as_str(), value) {
            names.extend(nested.keys().cloned());
        }
    }
    names
}

impl Block {
    fn layer(&mut self, top: Block) {
        merge_map(&mut self.settings, top.settings);
        // A folder plugin replaces a global one of its folder name, which agy couldn't copy
        // into one workspace beside it.
        self.plugin_dirs.retain(|dir| {
            !top.plugin_dirs
                .iter()
                .any(|d| d.file_name() == dir.file_name())
        });
        self.plugin_dirs.extend(top.plugin_dirs);
        self.mcp_servers.extend(top.mcp_servers);
    }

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
        (Value::Object(base), Value::Object(top)) => merge_map(base, top),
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
