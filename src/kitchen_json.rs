//! `.kitchen.json` in the kitchen folder: extra configuration each role's agents get, per CLI,
//! layered on what that CLI already gives the folder for one launch. Without the file kitchen
//! adds nothing about an agent's tools.

use anyhow::{Result, anyhow};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::{collections::BTreeMap, path::Path, path::PathBuf};

pub const FILE: &str = ".kitchen.json";

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct File {
    sous: Sous,
    cooks: Cooks,
}

/// The sous is always Claude.
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Sous {
    claude: Block,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Cooks {
    claude: Block,
    codex: Codex,
    agy: Block,
}

/// A Claude or agy block: `settings` is that CLI's own settings format.
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Block {
    pub settings: Map<String, Value>,
    /// Folders relative to the kitchen folder, each one plugin loaded without installing it.
    pub plugin_dirs: Vec<PathBuf>,
    /// Servers in the `.mcp.json` server format.
    pub mcp_servers: Map<String, Value>,
    pub env: BTreeMap<String, String>,
}

/// Codex takes per-thread `config` instead of settings, and has no plugin folders.
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Codex {
    pub config: Map<String, Value>,
    pub mcp_servers: Map<String, Value>,
    pub env: BTreeMap<String, String>,
}

/// Environment variables kitchen sets for every agent, besides `KITCHEN_*`.
pub const OWNED_ENV: [&str; 2] = [
    "CLAUDE_CODE_DISABLE_AUTO_MEMORY",
    "CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION",
];

/// Reads and checks the file in the kitchen folder `folder`, resolving plugin folders against it.
pub fn read(folder: &Path) -> Result<File> {
    let path = folder.join(FILE);
    let text = match std::fs::read_to_string(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(File::default()),
        text => text,
    };
    text.map_err(|e| e.to_string())
        .and_then(|t| serde_json::from_str::<File>(&t).map_err(|e| e.to_string()))
        .and_then(|mut file| file.check(folder).map(|()| file))
        .map_err(|e| anyhow!("{}: {e}. Fix that file, then try again.", path.display()))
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

    /// Refuses keys kitchen sets itself and plugin folders that aren't folders.
    fn check(&mut self, folder: &Path) -> Result<(), String> {
        let owned = |key: &str| Err(format!("{key} is set by kitchen; remove it"));
        let own_plugins = [
            include_str!("../plugin/.claude-plugin/plugin.json"),
            include_str!("../plugin-view/.claude-plugin/plugin.json"),
        ]
        .map(|manifest| serde_json::from_str::<Value>(manifest).unwrap()["name"].clone());
        let Cooks { claude, codex, agy } = &mut self.cooks;
        for (at, block) in [
            ("sous.claude", &mut self.sous.claude),
            ("cooks.claude", claude),
            ("cooks.agy", agy),
        ] {
            let claude = at.ends_with("claude");
            let owned_settings: &[&str] = if claude {
                // Turning off every hook would silence kitchen's delivery and report hooks.
                &[
                    "statusLine",
                    "skipDangerousModePermissionPrompt",
                    "disableAllHooks",
                ]
            } else {
                &["trustedWorkspaces", "statusLine"]
            };
            if let Some(key) = owned_settings
                .iter()
                .find(|k| block.settings.contains_key(**k))
            {
                return owned(&format!("{at}.settings.{key}"));
            }
            let keys = |key| {
                block
                    .settings
                    .get(key)
                    .and_then(Value::as_object)
                    .into_iter()
                    .flatten()
            };
            if let Some(key) = keys("env").map(|e| e.0).find(|k| claude && owned_env(k)) {
                return owned(&format!("{at}.settings.env.{key}"));
            }
            let own = |id: &String| {
                own_plugins
                    .iter()
                    .any(|own| own == id.split('@').next().unwrap())
            };
            if let Some(id) = keys("enabledPlugins")
                .map(|p| p.0)
                .find(|id| claude && own(id))
            {
                return owned(&format!("{at}.settings.enabledPlugins.{id}"));
            }
            for dir in &mut block.plugin_dirs {
                *dir = folder.join(&*dir);
                if !dir.is_dir() {
                    return Err(format!(
                        "{at}.pluginDirs has {}, which isn't a folder",
                        dir.display()
                    ));
                }
            }
            check_common(at, &block.mcp_servers, &block.env)?;
        }
        // Kitchen sets the cook's environment through this table; `env` adds to it.
        if let Some(key) = codex
            .config
            .keys()
            .find(|k| k.starts_with("shell_environment_policy"))
        {
            return owned(&format!("cooks.codex.config.{key}"));
        }
        check_common("cooks.codex", &codex.mcp_servers, &codex.env)
    }
}

fn check_common(
    at: &str,
    servers: &Map<String, Value>,
    env: &BTreeMap<String, String>,
) -> Result<(), String> {
    if let Some(name) = servers.iter().find(|s| !s.1.is_object()).map(|s| s.0) {
        return Err(format!("{at}.mcpServers.{name} isn't a server entry"));
    }
    match env.keys().find(|k| owned_env(k)) {
        Some(key) => Err(format!("{at}.env.{key} is set by kitchen; remove it")),
        None => Ok(()),
    }
}

fn owned_env(key: &str) -> bool {
    key.starts_with("KITCHEN_") || OWNED_ENV.contains(&key)
}
