//! Cook roles: the built-ins kitchen installs, and custom roles read from a project's
//! `.kitchen/roles/<role>.md` or the wiki's `roles/<role>.md`. Kitchen only reads custom role
//! files, at every launch, so an edit applies the next time the agent starts or resumes.

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};

fn builtin(role: &str) -> bool {
    role == "sous" || crate::claude::ROLES.iter().any(|(r, _)| *r == role)
}

/// A custom role name is a file name in the role folders, so it cannot name a path.
fn valid(role: &str) -> bool {
    !role.is_empty()
        && role
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
}

/// Where a custom role is looked for, in order: the source checkout's project folder (as for
/// config), then the kitchen's wiki.
fn places(home: &Path) -> Result<[PathBuf; 2]> {
    let project = crate::project::read(home)?;
    let source = project.source.unwrap_or(project.cwd);
    Ok([
        source.join(".kitchen/roles"),
        crate::project::wiki(home)?.0.join("roles"),
    ])
}

/// The custom role file for `role`, or an error naming every place it was looked for.
fn custom(home: &Path, role: &str) -> Result<PathBuf> {
    if !valid(role) {
        bail!("invalid role name: {role}; use letters, digits, underscore or hyphen");
    }
    let candidates = places(home)?.map(|dir| dir.join(format!("{role}.md")));
    if let Some(found) = candidates.iter().find(|path| path.is_file()) {
        return Ok(found.clone());
    }
    bail!(
        "unknown role: {role}; not built in and no {} or {} (kitchen roles)",
        candidates[0].display(),
        candidates[1].display()
    )
}

/// Refuses a role that is neither built in nor found as a custom role file.
pub fn check(home: &Path, role: &str) -> Result<()> {
    if !builtin(role) {
        custom(home, role)?;
    }
    Ok(())
}

/// The installed standing instructions for a built-in role.
pub fn installed(home: &Path, role: &str) -> PathBuf {
    home.join(format!("plugin/roles/{role}.md"))
}

/// The standing instructions for `role`, read now. A custom role is layered on `_default`.
pub fn text(home: &Path, role: &str) -> Result<String> {
    if builtin(role) {
        return fs::read_to_string(installed(home, role))
            .with_context(|| format!("reading role {role}"));
    }
    let path = custom(home, role)?;
    let extra = fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    Ok(format!(
        "{}\n{extra}",
        fs::read_to_string(installed(home, "_default")).context("reading role _default")?
    ))
}

/// The built-in roles, then every custom role found for the kitchen at `home`, each with the file
/// it came from. A project role hides a wiki role of the same name; a built-in name hides both.
pub fn list(home: Option<&Path>) -> Result<Value> {
    let mut roles: Vec<Value> = crate::claude::ROLES
        .iter()
        .map(|(name, _)| json!({"name": name, "source": "built-in"}))
        .collect();
    let Some(home) = home else {
        return Ok(json!({ "roles": roles }));
    };
    for dir in places(home)? {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut found: Vec<_> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|e| e == "md") && path.is_file())
            .collect();
        found.sort();
        for path in found {
            let Some(name) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if valid(name) && !builtin(name) && !roles.iter().any(|r| r["name"] == name) {
                roles.push(json!({"name": name, "source": path}));
            }
        }
    }
    Ok(json!({ "roles": roles }))
}
