use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Serialize, Deserialize)]
pub struct Project {
    pub name: String,
    pub cwd: PathBuf,
}

pub fn read(home: &Path) -> Result<Project> {
    Ok(serde_json::from_slice(&fs::read(
        home.join("project.json"),
    )?)?)
}

pub fn resolve(root: &Path, name: Option<&str>, cwd: &Path, create: bool) -> Result<PathBuf> {
    let kitchens = root.join("kitchens");
    fs::create_dir_all(&kitchens)?;
    if let Some(name) = name {
        let mut matches = Vec::new();
        for entry in fs::read_dir(&kitchens)? {
            let path = entry?.path();
            if path.join("project.json").exists()
                && (read(&path)?.name == name || path.file_name().is_some_and(|id| id == name))
            {
                matches.push(path);
            }
        }
        return match matches.len() {
            0 => bail!("unknown kitchen: {name}"),
            1 => Ok(matches.remove(0)),
            _ => bail!("ambiguous kitchen name: {name}; use the kitchen id from status"),
        };
    }
    if let Some(instance) = std::env::var_os("KITCHEN_INSTANCE") {
        return Ok(PathBuf::from(instance));
    }
    let cwd = fs::canonicalize(cwd)?;
    if let Some(home) = saved_home(&kitchens, &cwd)? {
        return Ok(home);
    }
    let home = kitchens.join(key(&cwd));
    if !home.join("project.json").exists() {
        if !create {
            bail!("no kitchen for this folder; run kitchen open");
        }
        fs::create_dir_all(&home)?;
        let project = Project {
            name: cwd
                .file_name()
                .context("project folder has no name")?
                .to_string_lossy()
                .into_owned(),
            cwd,
        };
        crate::platform::atomic(&home.join("project.json"), &serde_json::to_vec(&project)?)?;
    }
    Ok(home)
}

fn key(path: impl AsRef<Path>) -> String {
    crate::runtime::path_id(path.as_ref())
}

fn saved_home(kitchens: &Path, cwd: &Path) -> Result<Option<PathBuf>> {
    let home = kitchens.join(key(cwd));
    if home.join("project.json").exists() {
        return Ok(Some(home));
    }
    // Saved project paths let older directory IDs keep their state and sockets.
    for entry in fs::read_dir(kitchens)? {
        let home = entry?.path();
        if home.join("project.json").exists() && read(&home)?.cwd == cwd {
            return Ok(Some(home));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_id_is_stable() {
        assert_eq!(key(Path::new("/example/kitchen")), "1c69126c541d6a37");
    }

    #[test]
    fn saved_directory_is_reused_when_its_id_differs() {
        let root = tempfile::tempdir_in(
            std::env::var_os("KITCHEN_HOME").unwrap_or_else(|| std::env::temp_dir().into()),
        )
        .unwrap();
        let cwd = root.path().join("project");
        fs::create_dir(&cwd).unwrap();
        let saved = root.path().join("kitchens/legacy-id");
        fs::create_dir_all(&saved).unwrap();
        let project = Project {
            name: "project".into(),
            cwd: fs::canonicalize(&cwd).unwrap(),
        };
        fs::write(
            saved.join("project.json"),
            serde_json::to_vec(&project).unwrap(),
        )
        .unwrap();
        for create in [false, true] {
            assert_eq!(resolve(root.path(), None, &cwd, create).unwrap(), saved);
        }
        assert_eq!(
            fs::read_dir(root.path().join("kitchens")).unwrap().count(),
            1
        );
    }
}
