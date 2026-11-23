//! What agy would load besides kitchen's own files. agy 1.5.14 has no per-session way to leave
//! out a project's MCP servers, plugins or hooks, so kitchen refuses to start it where any could
//! load, and warns about the user's own global MCP servers and plugins.
use anyhow::{Result, anyhow, bail};
use serde_json::Value;
use std::{
    collections::BTreeSet,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

/// The folder names agy searches for customizations in each root.
const DOT_FOLDERS: [&str; 4] = [".agents", ".agent", "_agents", "_agent"];
/// Entries in a dot folder that load code or servers: MCP, hooks, plugins and sidecars.
const LOADERS: [&str; 6] = [
    "mcp_config.json",
    "hooks.json",
    "plugins",
    "plugins.json",
    "sidecars.json",
    "sidecars",
];
/// Names that mark a plugin anywhere inside a dot folder.
const PLUGIN_MARKERS: [&str; 3] = ["plugin.json", ".antigravity-plugin", ".gemini-plugin"];
const MAX_DEPTH: usize = 16;

fn unchecked(path: &Path, error: impl std::fmt::Display) -> anyhow::Error {
    anyhow!("cannot check agy discovery in {}: {error}", path.display())
}

/// The refusal for files agy would load that kitchen doesn't manage.
pub fn refusal(found: &[String]) -> anyhow::Error {
    anyhow!(
        "agy would load {}; kitchen cannot exclude project MCP servers, plugins or hooks for one session. Move them, or use a Claude or Codex cook.",
        found.join(", ")
    )
}

/// Every folder agy searches from `dirs`: each one, every ancestor up to `/`, and the personal
/// folder a root's `.gemini/config.json` names, with `{user}` replaced by `user`.
fn roots(dirs: &[PathBuf], user: &str) -> Result<BTreeSet<PathBuf>> {
    let mut roots: BTreeSet<_> = dirs
        .iter()
        .flat_map(|dir| dir.ancestors().map(Path::to_path_buf))
        .collect();
    let mut personal = Vec::new();
    for root in &roots {
        let config = root.join(".gemini/config.json");
        let bytes = match fs::read(&config) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => return Err(unchecked(&config, e)),
        };
        let value: Value = serde_json::from_slice(&bytes).map_err(|e| unchecked(&config, e))?;
        match &value["personal_customization_dir"] {
            Value::Null => {}
            Value::String(dir) => personal.push(root.join(dir.replace("{user}", user))),
            other => return Err(unchecked(&config, format!("unexpected {other}"))),
        }
    }
    roots.extend(personal);
    Ok(roots)
}

/// Fails unless agy, started with `dirs` in its workspace, would load nothing that runs code
/// from a dot folder outside `own`.
pub fn project(dirs: &[PathBuf], own: &Path, user: &str) -> Result<()> {
    let mut found = Vec::new();
    for root in roots(dirs, user)? {
        for name in DOT_FOLDERS {
            let dot = root.join(name);
            if dot.starts_with(own) {
                continue;
            }
            match fs::metadata(&dot) {
                Ok(m) if m.is_dir() => {}
                Ok(_) => continue,
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                Err(e) => return Err(unchecked(&dot, e)),
            }
            for loader in LOADERS {
                let path = dot.join(loader);
                match fs::symlink_metadata(&path) {
                    Ok(_) => found.push(path.display().to_string()),
                    Err(e) if e.kind() == ErrorKind::NotFound => {}
                    Err(e) => return Err(unchecked(&path, e)),
                }
            }
            plugins(&dot, 0, &mut found)?;
        }
    }
    if !found.is_empty() {
        return Err(refusal(&found));
    }
    Ok(())
}

fn plugins(dir: &Path, depth: usize, found: &mut Vec<String>) -> Result<()> {
    if depth > MAX_DEPTH {
        return Err(unchecked(dir, "folders nest too deeply"));
    }
    for entry in fs::read_dir(dir).map_err(|e| unchecked(dir, e))? {
        let path = entry.map_err(|e| unchecked(dir, e))?.path();
        if path
            .file_name()
            .is_some_and(|n| PLUGIN_MARKERS.iter().any(|m| n == *m))
        {
            found.push(path.display().to_string());
            continue;
        }
        match fs::metadata(&path) {
            Ok(m) if m.is_dir() => plugins(&path, depth + 1, found)?,
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(unchecked(&path, e)),
        }
    }
    Ok(())
}

/// Fails if agy has user-global hooks under `gemini` (`~/.gemini`): they would run in every
/// cook with kitchen's environment.
pub fn global_hooks(gemini: &Path) -> Result<()> {
    let hooks: Vec<_> = ["config/hooks.json", "antigravity-cli/hooks.json"]
        .iter()
        .map(|p| gemini.join(p))
        .filter(|p| fs::symlink_metadata(p).is_ok())
        .map(|p| p.display().to_string())
        .collect();
    if !hooks.is_empty() {
        bail!(
            "agy would run the global hooks in {}; they would run in every cook with kitchen's environment. Move them, or use a Claude or Codex cook.",
            hooks.join(", ")
        );
    }
    Ok(())
}

/// Warnings naming the user's global MCP servers and plugins under `gemini`, plus those
/// `plugin_list` (`agy plugin list --json`) names. They are the user's own tools, as Claude
/// cooks keep user MCP servers.
pub fn global_tools(gemini: &Path, plugin_list: &str) -> Vec<String> {
    let mut warnings = Vec::new();
    let config = gemini.join("config");
    let mcp = config.join("mcp_config.json");
    match fs::read(&mcp) {
        Ok(bytes) if bytes.iter().all(u8::is_ascii_whitespace) => {}
        Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
            Ok(v) => {
                let names: Vec<_> = v["mcpServers"]
                    .as_object()
                    .map(|servers| servers.keys().cloned().collect())
                    .unwrap_or_default();
                if !names.is_empty() {
                    warnings.push(format!(
                        "agy cooks load your global MCP servers from {}: {}",
                        mcp.display(),
                        names.join(", ")
                    ));
                }
            }
            Err(e) => warnings.push(format!("cannot read {}: {e}", mcp.display())),
        },
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => warnings.push(format!("cannot read {}: {e}", mcp.display())),
    }
    let mut plugins: BTreeSet<String> = serde_json::from_str::<Value>(plugin_list)
        .ok()
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .map(|p| {
            p["name"]
                .as_str()
                .map_or_else(|| p.to_string(), String::from)
        })
        .collect();
    if let Ok(entries) = fs::read_dir(config.join("plugins")) {
        plugins.extend(
            entries
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned()),
        );
    }
    if let Ok(bytes) = fs::read(config.join("plugins.json")) {
        let registered = serde_json::from_slice::<Value>(&bytes).unwrap_or_default();
        let entries = registered["entries"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        plugins.extend(entries.iter().map(|e| {
            e["path"]
                .as_str()
                .or(e["name"].as_str())
                .map_or_else(|| e.to_string(), String::from)
        }));
    }
    if !plugins.is_empty() {
        warnings.push(format!(
            "agy cooks load your global plugins: {}",
            plugins.into_iter().collect::<Vec<_>>().join(", ")
        ));
    }
    warnings
}

/// Fails unless every hook in agy's `/hooks` listing runs `ours`, and at least one does, which
/// shows the listing came from this workspace.
pub fn hooks(listing: &str, ours: &str) -> Result<()> {
    let mut seen = false;
    let mut foreign = Vec::new();
    for line in listing.lines().filter(|l| !l.trim().is_empty()) {
        let fields: Vec<_> = line.split('\t').collect();
        let [group, _, event, _, _, command] = fields[..] else {
            bail!("cannot read agy's hook list: {line}");
        };
        if command == ours {
            seen = true;
        } else {
            foreign.push(format!("{group} {event}: {command}"));
        }
    }
    if !foreign.is_empty() {
        bail!(
            "agy would run hooks kitchen doesn't manage ({}); they could change how a cook's turn ends. Move them, or use a Claude or Codex cook.",
            foreign.join("; ")
        );
    }
    if !seen {
        bail!("cannot check agy hooks: agy did not list kitchen's own hooks");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOOKS: &str = include_str!("../../tests/agy-1.5.14/hooks.tsv");

    fn tree(base: &Path, files: &[&str]) {
        for file in files {
            let path = base.join(file);
            if file.ends_with('/') {
                fs::create_dir_all(path).unwrap();
            } else {
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, "{}").unwrap();
            }
        }
    }

    #[test]
    fn refuses_every_loader_under_every_dot_folder() {
        for dot in DOT_FOLDERS {
            for loader in [
                "mcp_config.json",
                "hooks.json",
                "plugins/",
                "plugins.json",
                "sidecars.json",
                "sidecars/",
                "skills/x/plugin.json",
                "rules/deep/.antigravity-plugin/",
                ".gemini-plugin/",
            ] {
                let dir = tempfile::tempdir().unwrap();
                let base = fs::canonicalize(dir.path()).unwrap();
                tree(&base, &[&format!("p/{dot}/{loader}"), "p/w/"]);
                let error = project(&[base.join("p/w")], &base.join("own"), "u")
                    .unwrap_err()
                    .to_string();
                let want = base.join("p").join(dot).join(loader.trim_end_matches('/'));
                assert!(error.contains(&want.display().to_string()), "{error}");
                assert!(error.starts_with("agy would load "), "{error}");
            }
        }
    }

    #[test]
    fn allows_text_customizations_and_kitchens_own_folder() {
        let dir = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(dir.path()).unwrap();
        tree(
            &base,
            &[
                "w/AGENTS.md",
                "w/GEMINI.md",
                "w/.agents/rules/a.md",
                "w/.agents/skills/s/SKILL.md",
                "w/.agents/agents/a.md",
                "w/.agents/workflows/w.md",
                "w/.agents/skills.json",
                "w/.agents/rules.json",
                "w/.agents/agents.json",
                "own/.agents/hooks.json",
            ],
        );
        project(&[base.join("w"), base.join("own")], &base.join("own"), "u").unwrap();
    }

    #[test]
    fn walks_above_a_git_root_and_into_the_personal_folder() {
        let dir = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(dir.path()).unwrap();
        tree(
            &base,
            &["a/.agents/mcp_config.json", "a/repo/.git/", "a/repo/w/"],
        );
        let error = project(&[base.join("a/repo/w")], &base.join("own"), "u").unwrap_err();
        assert!(error.to_string().contains("a/.agents/mcp_config.json"));
        let dir = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(dir.path()).unwrap();
        fs::create_dir_all(base.join("r/.gemini")).unwrap();
        fs::write(
            base.join("r/.gemini/config.json"),
            r#"{"personal_customization_dir":"people/{user}"}"#,
        )
        .unwrap();
        tree(&base, &["r/people/ana/_agent/hooks.json", "r/w/"]);
        let error = project(&[base.join("r/w")], &base.join("own"), "ana").unwrap_err();
        assert!(error.to_string().contains("people/ana/_agent/hooks.json"));
        project(&[base.join("r/w")], &base.join("own"), "bob").unwrap();
        fs::write(base.join("r/.gemini/config.json"), "{").unwrap();
        let error = project(&[base.join("r/w")], &base.join("own"), "bob").unwrap_err();
        assert!(
            error
                .to_string()
                .starts_with("cannot check agy discovery in ")
        );
    }

    #[test]
    fn an_unreadable_dot_folder_refuses() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(dir.path()).unwrap();
        tree(&base, &["w/.agents/skills/"]);
        let locked = base.join("w/.agents/skills");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let result = project(&[base.join("w")], &base.join("own"), "u");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        let error = result.unwrap_err().to_string();
        assert!(
            error.contains("cannot check agy discovery in") && error.contains("skills"),
            "{error}"
        );
    }

    #[test]
    fn global_hooks_refuse_and_global_mcp_and_plugins_warn() {
        let dir = tempfile::tempdir().unwrap();
        let gemini = dir.path();
        tree(gemini, &["config/"]);
        fs::write(gemini.join("config/mcp_config.json"), "").unwrap();
        assert_eq!(global_tools(gemini, "[]"), Vec::<String>::new());
        fs::write(
            gemini.join("config/mcp_config.json"),
            r#"{"mcpServers":{"notes":{},"search":{}}}"#,
        )
        .unwrap();
        tree(gemini, &["config/plugins/local/"]);
        fs::write(
            gemini.join("config/plugins.json"),
            r#"{"entries":[{"path":"/opt/p"}]}"#,
        )
        .unwrap();
        let warnings = global_tools(gemini, r#"[{"name":"builtin"}]"#);
        assert!(
            warnings[0].ends_with("mcp_config.json: notes, search"),
            "{warnings:?}"
        );
        assert_eq!(
            warnings[1],
            "agy cooks load your global plugins: /opt/p, builtin, local"
        );
        for hooks in ["config/hooks.json", "antigravity-cli/hooks.json"] {
            tree(gemini, &[hooks]);
            let error = global_hooks(gemini).unwrap_err().to_string();
            assert!(error.contains(hooks), "{error}");
            fs::remove_file(gemini.join(hooks)).unwrap();
        }
    }

    #[test]
    fn hook_listing_allows_only_kitchens_own() {
        let ours = "/bin/true kitstop";
        let error = hooks(HOOKS, ours).unwrap_err().to_string();
        assert!(
            error.contains(
                "kitchen PreToolUse: /bin/true kitpre; proj SessionStart: /bin/echo projhook"
            ),
            "{error}"
        );
        let own: String = HOOKS
            .lines()
            .filter(|l| l.ends_with(ours))
            .map(|l| format!("{l}\n"))
            .collect();
        hooks(&own, ours).unwrap();
        assert!(
            hooks("", ours)
                .unwrap_err()
                .to_string()
                .contains("did not list")
        );
        assert!(
            hooks("odd line\n", ours)
                .unwrap_err()
                .to_string()
                .contains("cannot read")
        );
    }
}
