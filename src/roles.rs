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

/// A custom role name is a file name in the role folders, so it cannot name a path or a hidden file.
fn valid(role: &str) -> bool {
    role.bytes()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric())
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

/// The custom role file for `role`, or every place it was looked for.
fn lookup(home: &Path, role: &str) -> Result<Result<PathBuf, [PathBuf; 2]>> {
    let candidates = places(home)?.map(|dir| dir.join(format!("{role}.md")));
    Ok(match candidates.iter().find(|path| path.is_file()) {
        Some(found) => Ok(found.clone()),
        None => Err(candidates),
    })
}

/// The custom role file for `role`, or an error naming every place it was looked for.
fn custom(home: &Path, role: &str) -> Result<PathBuf> {
    if !valid(role) {
        bail!(
            "Invalid role name {role}: start with a letter or digit, then use only letters, digits, underscores and hyphens."
        );
    }
    lookup(home, role)?.or_else(|[project, wiki]| {
        bail!(
            "Unknown role {role}: it isn't built in, and neither {} nor {} exists. Add one of those files, or run kitchen roles to see the roles you can use.",
            project.display(),
            wiki.display()
        )
    })
}

/// The installed standing instructions for a built-in role.
fn installed(home: &Path, role: &str) -> PathBuf {
    home.join(format!("plugin/roles/{role}.md"))
}

/// A custom role's text: `_default`'s, then the file's.
fn layered(home: &Path, extra: &str) -> Result<String> {
    Ok(format!("{}\n{extra}", text(home, "_default")?))
}

/// The standing instructions for `role`, read now.
pub fn text(home: &Path, role: &str) -> Result<String> {
    if builtin(role) {
        return fs::read_to_string(installed(home, role))
            .with_context(|| format!("reading role {role}"));
    }
    let path = custom(home, role)?;
    layered(
        home,
        &fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?,
    )
}

/// Why an agent relaunched without its custom role.
pub enum Problem {
    /// No file in either place, given in lookup order.
    Missing([PathBuf; 2]),
    /// The file exists but couldn't be read.
    Unreadable(String),
}

impl Problem {
    /// What the sous is told about agent `name` saved with `role`.
    pub fn warning(&self, name: &str, role: &str) -> String {
        match self {
            Self::Missing([project, wiki]) => format!(
                "{name} restarted with only the _default role: role {role} has no file at {} or {}. Restore one of them, and {name} gets the role the next time it starts or resumes.",
                project.display(),
                wiki.display()
            ),
            Self::Unreadable(cause) => format!(
                "{name} restarted with only the _default role, because its role file for {role} couldn't be read ({cause}). Fix the file, and {name} gets the role the next time it starts or resumes."
            ),
        }
    }
}

/// The text for relaunching an agent saved with `role`. A role file that has gone missing or
/// unreadable since hire must not strand the agent, so it falls back to `_default` and says why.
pub fn for_resume(home: &Path, role: &str) -> Result<(String, Option<Problem>)> {
    if builtin(role) {
        return Ok((text(home, role)?, None));
    }
    let problem = match lookup(home, role)? {
        Err(places) => Problem::Missing(places),
        Ok(path) => match fs::read_to_string(&path) {
            Ok(extra) => return Ok((layered(home, &extra)?, None)),
            Err(error) => Problem::Unreadable(format!("{}: {error}", path.display())),
        },
    };
    Ok((text(home, "_default")?, Some(problem)))
}

/// Identifies a role text, so a resume can tell whether the conversation already has it.
pub fn hash(text: &str) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(text)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The built-in roles, then every custom role found for the kitchen at `home`, and where each came
/// from. A project role hides a wiki role of the same name; a built-in name hides both.
pub fn list(home: Option<&Path>) -> Result<Value> {
    let mut sources: Vec<(String, Value)> = crate::claude::ROLES
        .iter()
        .map(|(name, _)| (name.to_string(), json!("built-in")))
        .collect();
    if let Some(home) = home {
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
                if valid(name) && !builtin(name) && !sources.iter().any(|(n, _)| n == name) {
                    sources.push((name.into(), json!(path)));
                }
            }
        }
    }
    Ok(json!({
        "roles": sources.iter().map(|(name, _)| name).collect::<Vec<_>>(),
        "sources": sources.into_iter().collect::<serde_json::Map<_, _>>(),
    }))
}
