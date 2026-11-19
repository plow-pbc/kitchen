use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    hash::{Hash, Hasher},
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
            0 => bail!("unknown kitchen: {name}; run kitchen open from that project folder first"),
            1 => Ok(matches.remove(0)),
            _ => bail!("ambiguous kitchen name: {name}; use the kitchen id from status"),
        };
    }
    let cwd = fs::canonicalize(cwd)?;
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    cwd.hash(&mut hash);
    let home = kitchens.join(format!("{:016x}", hash.finish()));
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
