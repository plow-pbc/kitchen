//! Kitchen settings: `config.toml` in the kitchen root (global) and in the project's `.kitchen`
//! folder. Each key resolves on its own: project over global over the built-in default. `review`
//! is read from the global file only.
//!
//! The supervisor resolves settings when it starts an agent (opening a kitchen, hiring a cook, or
//! restarting one with `open --resume`) and saves the result on the agent, so editing a file later
//! never changes an agent that is still running. When the supervisor starts, it also gives every
//! stopped agent the current setting, so the agent's next launch, and any Codex resume of its
//! thread, uses it. Kitchen only reads these files; it never writes them, and it never writes
//! Claude's or Codex's own settings.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{fs, io::ErrorKind, path::Path};

/// Whether agents ask before risky actions (`auto`) or never ask (`yolo`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Permissions {
    #[default]
    Auto,
    Yolo,
}

/// Where agents run: tmux panes, or tabs of a Rex session of the kitchen's own.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Host {
    #[default]
    Tmux,
    Rex,
}

/// Who reviews each chunk: `reviewer` cooks, or the knightwatch CLI run by the sous.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Review {
    #[default]
    Cooks,
    Knightwatch,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    permissions: Option<Permissions>,
    host: Option<Host>,
    review: Option<Review>,
}

/// The settings in effect for one kitchen, with the file each value came from.
#[derive(Debug, Serialize)]
pub struct Effective {
    pub permissions: Permissions,
    /// The settings file that set `permissions`, or `default`.
    pub source: String,
    pub host: Host,
    /// The settings file that set `host`, or `default`.
    pub host_source: String,
}

/// Settings for the project folder `project` under the kitchen root `root`.
pub fn resolve(root: &Path, project: &Path) -> Result<Effective> {
    let mut effective = Effective {
        permissions: Permissions::default(),
        source: "default".into(),
        host: Host::default(),
        host_source: "default".into(),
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
        if let Some(host) = file.host {
            effective.host = host;
            effective.host_source = path.display().to_string();
        }
    }
    Ok(effective)
}

/// Settings for the kitchen at `home`. A worktree kitchen reads its source checkout's project
/// file, as it does the open and close scripts.
pub fn for_kitchen(home: &Path) -> Result<Effective> {
    let root = crate::project::kitchen_root(home)
        .context("invariant: a kitchen lives in <root>/kitchens/<id>")?;
    resolve(root, crate::project::read(home)?.config_folder())
}

/// The review mode in the global file only; the sous reads it each time it launches.
pub fn review(root: &Path) -> Result<Review> {
    let file = read(&root.join("config.toml"))?;
    Ok(file.and_then(|file| file.review).unwrap_or_default())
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
    fn host_defaults_to_tmux_and_a_project_can_choose_rex() {
        let dir = tempfile::tempdir().unwrap();
        let (root, project) = (dir.path().join("root"), dir.path().join("project"));
        write(&root.join("config.toml"), "permissions = \"yolo\"\n");
        let e = resolve(&root, &project).unwrap();
        assert_eq!((e.host, e.host_source.as_str()), (Host::Tmux, "default"));
        let local = project.join(".kitchen/config.toml");
        write(&local, "host = \"rex\"\n");
        let e = resolve(&root, &project).unwrap();
        assert_eq!(e.host, Host::Rex);
        assert_eq!(e.host_source, local.display().to_string());
        assert_eq!(e.permissions, Permissions::Yolo);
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
