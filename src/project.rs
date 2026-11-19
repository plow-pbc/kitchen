use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    process::Command,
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
    if let Some(instance) = std::env::var_os("KITCHEN_INSTANCE")
        && let Ok(instance) = fs::canonicalize(instance)
        && instance.parent() == Some(fs::canonicalize(&kitchens)?.as_path())
        && read(&instance).is_ok()
    {
        return Ok(instance);
    }
    let cwd = fs::canonicalize(cwd)?;
    let top = git(&cwd, &["rev-parse", "--show-toplevel"]).map(PathBuf::from);
    for parent in cwd.ancestors() {
        let home = kitchens.join(key(parent));
        if home.join("project.json").exists() {
            return Ok(home);
        }
        if top.as_deref() == Some(parent) {
            break;
        }
    }
    let cwd = top.unwrap_or(cwd);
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

fn key(value: impl Hash) -> String {
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    value.hash(&mut hash);
    format!("{:016x}", hash.finish())
}
fn git(cwd: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .output()
        .ok()?;
    let text = String::from_utf8(out.stdout).ok()?.trim().to_owned();
    (out.status.success() && !text.is_empty()).then_some(text)
}
pub fn wiki(home: &Path) -> Result<PathBuf> {
    let cwd = read(home)?.cwd;
    let id = git(&cwd, &["config", "--get", "remote.origin.url"])
        .and_then(|url| {
            url.trim_end_matches('/')
                .trim_end_matches(".git")
                .rsplit(['/', ':'])
                .next()
                .map(str::to_owned)
        })
        .filter(|name| !name.is_empty() && name != "." && name != "..")
        .unwrap_or_else(|| {
            key(PathBuf::from(
                git(&cwd, &["rev-parse", "--show-toplevel"])
                    .unwrap_or_else(|| cwd.to_string_lossy().into_owned()),
            ))
        });
    let path = home
        .parent()
        .and_then(Path::parent)
        .context("invalid kitchen home")?
        .join("wiki")
        .join(id);
    fs::create_dir_all(path.parent().unwrap())?;
    if !path.exists() && home.join("wiki").is_dir() {
        fs::rename(home.join("wiki"), &path)?;
        crate::platform::link(&path, &home.join("wiki"))?;
    }
    fs::create_dir_all(&path)?;
    Ok(path)
}
pub fn list(root: &Path) -> Result<serde_json::Value> {
    let mut kitchens = Vec::new();
    if root.join("kitchens").exists() {
        for entry in fs::read_dir(root.join("kitchens"))? {
            let home = entry?.path();
            if !home.join("project.json").exists() {
                continue;
            }
            let project = read(&home)?;
            let running = crate::platform::request_timeout(
                &home,
                &serde_json::json!({"op":"wake"}),
                std::time::Duration::from_millis(200),
            )
            .is_ok();
            kitchens.push(serde_json::json!({"id":home.file_name().map(|id|id.to_string_lossy()),"name":project.name,"cwd":project.cwd,"running":running}));
        }
    }
    kitchens.sort_by_key(|k| k["id"].as_str().unwrap_or("").to_owned());
    Ok(serde_json::json!({"kitchens":kitchens}))
}
