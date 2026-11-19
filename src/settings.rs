//! Kitchen settings: `config.toml` in the kitchen root (global) and in the project's `.kitchen`
//! folder. Each key resolves on its own: project over global over the built-in default.
//!
//! The supervisor resolves settings when it hires an agent and saves the result on the agent, so a
//! file edited later never changes an agent that already exists. Kitchen only reads these files;
//! it never writes them, and it never writes Claude's or Codex's own settings.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

/// Whether agents ask before risky actions (`auto`) or never ask (`yolo`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Permissions {
    #[default]
    Auto,
    Yolo,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    permissions: Option<Permissions>,
    mcp_config: Option<PathBuf>,
}

/// The settings in effect for one kitchen, with the file each value came from.
#[derive(Debug, Serialize)]
pub struct Effective {
    pub permissions: Permissions,
    /// The settings file that set `permissions`, or `default`.
    pub source: String,
    /// An MCP config file the sous's Claude loads (`--mcp-config`); cooks never get it. A relative
    /// path is relative to the folder of the settings file that set it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp_config: Option<PathBuf>,
}

/// Settings for the project folder `project` under the kitchen root `root`.
pub fn resolve(root: &Path, project: &Path) -> Result<Effective> {
    let mut effective = Effective {
        permissions: Permissions::default(),
        source: "default".into(),
        mcp_config: None,
    };
    for path in [
        root.join("config.toml"),
        project.join(".kitchen/config.toml"),
    ] {
        let Some(file) = read(&path)? else {
            continue;
        };
        if let Some(permissions) = file.permissions {
            effective.permissions = permissions;
            effective.source = path.display().to_string();
        }
        if let Some(mcp_config) = file.mcp_config {
            effective.mcp_config = Some(path.with_file_name(mcp_config));
        }
    }
    Ok(effective)
}

/// Settings for the kitchen at `home`. A worktree kitchen reads its source checkout's project
/// file, as it does the open and close scripts.
pub fn for_kitchen(home: &Path) -> Result<Effective> {
    let project = crate::project::read(home)?;
    let root = home
        .parent()
        .and_then(Path::parent)
        .context("invariant: a kitchen lives in <root>/kitchens/<id>")?;
    resolve(root, &project.source.unwrap_or(project.cwd))
}

fn read(path: &Path) -> Result<Option<File>> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("reading {}", path.display())),
    };
    let file = toml::from_str(&text).with_context(|| {
        format!(
            "invalid settings in {}; fix it before opening or hiring",
            path.display()
        )
    })?;
    Ok(Some(file))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    #[test]
    fn project_overrides_global_overrides_default() {
        let dir = tempfile::tempdir().unwrap();
        let (root, project) = (dir.path().join("root"), dir.path().join("project"));
        let global = root.join("config.toml");
        let local = project.join(".kitchen/config.toml");

        let e = resolve(&root, &project).unwrap();
        assert_eq!(
            (e.permissions, e.source.as_str()),
            (Permissions::Auto, "default")
        );

        write(&global, "permissions = \"yolo\"\n");
        let e = resolve(&root, &project).unwrap();
        assert_eq!(e.permissions, Permissions::Yolo);
        assert_eq!(e.source, global.display().to_string());

        write(&local, "permissions = \"auto\"\n");
        let e = resolve(&root, &project).unwrap();
        assert_eq!(e.permissions, Permissions::Auto);
        assert_eq!(e.source, local.display().to_string());

        // A project file that leaves a key unset inherits the global value.
        write(&local, "");
        let e = resolve(&root, &project).unwrap();
        assert_eq!(e.permissions, Permissions::Yolo);
        assert_eq!(e.source, global.display().to_string());
    }

    #[test]
    fn unknown_keys_and_bad_values_name_the_file_and_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        for (text, key) in [
            ("models = \"opus\"\n", "models"),
            ("permissions = \"full\"\n", "permissions"),
        ] {
            write(&path, text);
            let error = format!("{:#}", resolve(dir.path(), dir.path()).unwrap_err());
            assert!(error.contains(&path.display().to_string()), "{error}");
            assert!(error.contains(key), "{error}");
        }
    }
}
