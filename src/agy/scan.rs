//! What agy would load besides kitchen's own files. agy 1.5.14 has no per-session way to leave
//! out a project's MCP servers, plugins or hooks, so kitchen refuses to start it where any could
//! load, and warns about the user's own global MCP servers and plugins. Only a verified absence
//! counts as absent: anything kitchen can't check refuses.
use anyhow::{Result, anyhow, bail};
use serde_json::Value;
use std::{
    collections::BTreeSet,
    fs,
    io::ErrorKind,
    path::{Component, Path, PathBuf},
};

/// The folder names agy searches for customizations in each root.
const DOT_FOLDERS: [&str; 4] = [".agents", ".agent", "_agents", "_agent"];
/// Entries at the top of a dot folder that load code or servers: MCP, hooks, plugins and
/// sidecars.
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
const CONFIG_LIMIT: u64 = 1024 * 1024;

fn unchecked(path: &Path, error: impl std::fmt::Display) -> anyhow::Error {
    anyhow!("cannot check agy discovery in {}: {error}", path.display())
}

/// Whether `path` exists, without following a final symlink. An error other than a missing
/// entry can't be checked.
fn present(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(unchecked(path, e)),
    }
}

/// A small regular file's bytes, or `None` when it is verified absent. Anything else, such as a
/// FIFO or a huge file, can't be checked. The file is checked as opened, and opening never
/// waits on a FIFO.
fn read_config(path: &Path) -> Result<Option<Vec<u8>>> {
    use std::{io::Read, os::unix::fs::OpenOptionsExt};
    let file = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
    {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        file => file.map_err(|e| unchecked(path, e))?,
    };
    let too_big = || unchecked(path, "not a regular file of at most 1 MiB");
    if !file.metadata().map_err(|e| unchecked(path, e))?.is_file() {
        return Err(too_big());
    }
    let mut bytes = Vec::new();
    file.take(CONFIG_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| unchecked(path, e))?;
    if bytes.len() as u64 > CONFIG_LIMIT {
        return Err(too_big());
    }
    Ok(Some(bytes))
}

/// Every folder agy searches from `dirs`: each one and every ancestor up to `/`, both as given
/// and as resolved, plus the personal folder a root's `.gemini/config.json` names.
fn roots(dirs: &[PathBuf], user: &str) -> Result<BTreeSet<PathBuf>> {
    let mut roots = BTreeSet::new();
    for dir in dirs {
        let real = fs::canonicalize(dir).map_err(|e| unchecked(dir, e))?;
        for path in [dir, &real] {
            roots.extend(path.ancestors().map(Path::to_path_buf));
        }
    }
    let mut personal = Vec::new();
    for root in &roots {
        let config = root.join(".gemini/config.json");
        let Some(bytes) = read_config(&config)? else {
            continue;
        };
        let value: Value = serde_json::from_slice(&bytes).map_err(|e| unchecked(&config, e))?;
        let dir = match &value["personal_customization_dir"] {
            Value::Null => continue,
            Value::String(dir) => Path::new(dir),
            other => return Err(unchecked(&config, format!("unexpected {other}"))),
        };
        // The folder as expanded must stay under its root, also once resolved.
        let relative = PathBuf::from(dir.to_string_lossy().replace("{user}", user));
        let path = root.join(&relative);
        let real = fs::canonicalize(&path).ok();
        let real_root = fs::canonicalize(root).map_err(|e| unchecked(root, e))?;
        if relative.is_absolute()
            || relative.components().any(|c| c == Component::ParentDir)
            || real.as_ref().is_some_and(|r| !r.starts_with(&real_root))
        {
            return Err(unchecked(&config, "unsafe personal_customization_dir"));
        }
        personal.extend(real);
        personal.push(path);
    }
    roots.extend(personal);
    Ok(roots)
}

/// Fails unless agy, started with `dirs` in its workspace, would load nothing that runs code
/// from a dot folder outside kitchen's own folder `own`.
pub fn project(dirs: &[PathBuf], own: &Path, user: &str) -> Result<()> {
    let own = fs::canonicalize(own).map_err(|e| unchecked(own, e))?;
    let mut found = BTreeSet::new();
    for root in roots(dirs, user)? {
        match fs::read_dir(&root) {
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => return Err(unchecked(&root, e)),
        }
        if fs::canonicalize(&root).map_err(|e| unchecked(&root, e))? == own {
            continue;
        }
        for name in DOT_FOLDERS {
            let dot = root.join(name);
            match fs::metadata(&dot) {
                Ok(m) if m.is_dir() => walk(&dot, 0, &mut found)?,
                Ok(_) => {}
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => return Err(unchecked(&dot, e)),
            }
        }
    }
    if !found.is_empty() {
        bail!(
            "Refused: agy would load {}, and kitchen can't turn them off for one cook. Move them out of the cook's folder and the folders above it, or hire a Claude or Codex cook.",
            found.into_iter().collect::<Vec<_>>().join(", ")
        );
    }
    Ok(())
}

/// Looks each name up rather than comparing directory entries, so a case-insensitive volume
/// finds `Plugin.JSON` as agy would.
fn walk(dir: &Path, depth: usize, found: &mut BTreeSet<String>) -> Result<()> {
    if depth > MAX_DEPTH {
        return Err(unchecked(dir, "folders nest too deeply"));
    }
    let loaders: &[&str] = if depth == 0 { &LOADERS } else { &[] };
    for name in PLUGIN_MARKERS.iter().chain(loaders) {
        let path = dir.join(name);
        if present(&path)? {
            found.insert(path.display().to_string());
        }
    }
    for entry in fs::read_dir(dir).map_err(|e| unchecked(dir, e))? {
        let path = entry.map_err(|e| unchecked(dir, e))?.path();
        match fs::metadata(&path) {
            Ok(m) if m.is_dir() => walk(&path, depth + 1, found)?,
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
    let mut hooks = Vec::new();
    for path in ["config/hooks.json", "antigravity-cli/hooks.json"].map(|p| gemini.join(p)) {
        if present(&path)? {
            hooks.push(path.display().to_string());
        }
    }
    if !hooks.is_empty() {
        bail!(
            "Refused: agy would run the global hooks in {} in every cook, with kitchen's environment, and kitchen can't turn them off for its cooks. Remove them from those files (this changes your own agy sessions too), or hire a Claude or Codex cook.",
            hooks.join(", ")
        );
    }
    Ok(())
}

/// Warnings naming the user's global MCP servers and plugins under `gemini`, plus those
/// `plugin_list` (`agy plugin list --json`, or why it failed) names. They are the user's own
/// tools, as Claude cooks keep user MCP servers.
pub fn global_tools(gemini: &Path, plugin_list: Result<String, String>) -> Vec<String> {
    let mut warnings = Vec::new();
    let config = gemini.join("config");
    let mut read = |path: &Path| match read_config(path) {
        Ok(Some(bytes)) if bytes.iter().all(u8::is_ascii_whitespace) => None,
        Ok(Some(bytes)) => serde_json::from_slice::<Value>(&bytes)
            .map_err(|e| warnings.push(format!("Can't read {}: {e}", path.display())))
            .ok(),
        Ok(None) => None,
        Err(e) => {
            warnings.push(format!("{e:#}"));
            None
        }
    };
    let mcp = config.join("mcp_config.json");
    let servers: Vec<_> = read(&mcp)
        .and_then(|v| {
            v["mcpServers"]
                .as_object()
                .map(|s| s.keys().cloned().collect())
        })
        .unwrap_or_default();
    let registered = read(&config.join("plugins.json"));
    if !servers.is_empty() {
        warnings.push(format!(
            "agy cooks load your global MCP servers from {}: {}",
            mcp.display(),
            servers.join(", ")
        ));
    }
    let name = |p: &Value| {
        p["path"]
            .as_str()
            .or(p["name"].as_str())
            .map_or_else(|| p.to_string(), String::from)
    };
    let mut plugins = BTreeSet::new();
    match plugin_list
        .and_then(|l| serde_json::from_str::<Vec<Value>>(&l).map_err(|e| e.to_string()))
    {
        Ok(listed) => plugins.extend(listed.iter().map(name)),
        Err(e) => warnings.push(format!(
            "Can't list agy's plugins (agy plugin list --json): {e}"
        )),
    }
    match fs::read_dir(config.join("plugins")) {
        Ok(entries) => plugins.extend(
            entries
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned()),
        ),
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => warnings.push(format!(
            "Can't list {}: {e}",
            config.join("plugins").display()
        )),
    }
    if let Some(entries) = registered.as_ref().and_then(|v| v["entries"].as_array()) {
        plugins.extend(entries.iter().map(name));
    }
    if !plugins.is_empty() {
        warnings.push(format!(
            "agy cooks load your global plugins: {}",
            plugins.into_iter().collect::<Vec<_>>().join(", ")
        ));
    }
    warnings
}

/// Fails unless agy's `/hooks` listing holds exactly kitchen's `expected` rows.
pub fn hooks(listing: &str, expected: &[String]) -> Result<()> {
    let mut rows: Vec<_> = listing.lines().filter(|l| !l.trim().is_empty()).collect();
    rows.sort();
    let foreign: Vec<_> = rows
        .iter()
        .filter(|row| !expected.iter().any(|e| e == *row))
        .map(|row| match row.split('\t').collect::<Vec<_>>()[..] {
            [group, _, event, _, _, command] => format!("{group} {event}: {command}"),
            _ => row.to_string(),
        })
        .collect();
    if !foreign.is_empty() {
        bail!(
            "Refused: agy would run hooks kitchen doesn't manage ({}); they could change how a cook's turn ends. Move them, or use a Claude or Codex cook.",
            foreign.join("; ")
        );
    }
    let mut expected: Vec<_> = expected.iter().map(String::as_str).collect();
    expected.sort();
    if rows != expected {
        bail!(
            "Can't check agy hooks: agy -p /hooks didn't list exactly kitchen's own hooks. Run agy -p /hooks to see why, then hire again."
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOOKS: &str = include_str!("../../tests/agy-1.5.14/hooks.tsv");

    fn tree(files: &[&str]) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(dir.path()).unwrap();
        for file in files {
            let path = base.join(file);
            if file.ends_with('/') {
                fs::create_dir_all(path).unwrap();
            } else {
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, "{}").unwrap();
            }
        }
        (dir, base)
    }

    fn check(base: &Path, dirs: &[&str], user: &str) -> Result<()> {
        fs::create_dir_all(base.join("own")).unwrap();
        let dirs: Vec<_> = dirs.iter().map(|d| base.join(d)).collect();
        project(&dirs, &base.join("own"), user)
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
                let (_dir, base) = tree(&[&format!("p/{dot}/{loader}"), "p/w/"]);
                let error = check(&base, &["p/w"], "u").unwrap_err().to_string();
                let want = base.join("p").join(dot).join(loader.trim_end_matches('/'));
                assert!(error.starts_with("Refused: agy would load "), "{error}");
                assert!(error.contains(&want.display().to_string()), "{error}");
            }
        }
    }

    #[test]
    fn allows_text_customizations_and_kitchens_own_folder() {
        let (_dir, base) = tree(&[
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
        ]);
        check(&base, &["w", "own"], "u").unwrap();
        // Only kitchen's folder itself is exempt, not a folder whose name merely starts with it.
        let (_dir, base) = tree(&["own-other/.agents/hooks.json"]);
        assert!(check(&base, &["own-other"], "u").is_err());
    }

    #[test]
    fn walks_the_logical_and_resolved_ancestors_and_the_personal_folder() {
        let (_dir, base) = tree(&["a/.agents/mcp_config.json", "a/repo/.git/", "a/repo/w/"]);
        let error = check(&base, &["a/repo/w"], "u").unwrap_err();
        assert!(error.to_string().contains("a/.agents/mcp_config.json"));
        let (_dir, base) = tree(&["real/.agents/hooks.json", "real/w/", "links/"]);
        std::os::unix::fs::symlink(base.join("real/w"), base.join("links/w")).unwrap();
        let error = check(&base, &["links/w"], "u").unwrap_err();
        assert!(
            error.to_string().contains("real/.agents/hooks.json"),
            "{error}"
        );
        let (_dir, base) = tree(&["r/people/ana/_agent/hooks.json", "r/w/"]);
        let config = base.join("r/.gemini/config.json");
        fs::create_dir_all(config.parent().unwrap()).unwrap();
        fs::write(&config, r#"{"personal_customization_dir":"people/{user}"}"#).unwrap();
        let error = check(&base, &["r/w"], "ana").unwrap_err();
        assert!(error.to_string().contains("people/ana/_agent/hooks.json"));
        check(&base, &["r/w"], "bob").unwrap();
        for (dir, user) in [
            ("/etc/{user}", "bob"),
            ("../{user}", "bob"),
            ("people/{user}", "../x"),
        ] {
            fs::write(&config, json_dir(dir)).unwrap();
            let error = check(&base, &["r/w"], user).unwrap_err().to_string();
            assert!(
                error.ends_with("unsafe personal_customization_dir"),
                "{error}"
            );
        }
        // A personal folder that resolves outside its root.
        fs::write(&config, json_dir("people/{user}")).unwrap();
        std::os::unix::fs::symlink("/tmp", base.join("r/people/eve")).unwrap();
        let error = check(&base, &["r/w"], "eve").unwrap_err().to_string();
        assert!(
            error.ends_with("unsafe personal_customization_dir"),
            "{error}"
        );
        fs::write(&config, "{").unwrap();
        let error = check(&base, &["r/w"], "bob").unwrap_err();
        assert!(
            error
                .to_string()
                .starts_with("cannot check agy discovery in ")
        );
    }

    fn json_dir(dir: &str) -> String {
        serde_json::json!({ "personal_customization_dir": dir }).to_string()
    }

    #[test]
    fn plugin_markers_are_looked_up_so_case_variants_count_where_the_volume_ignores_case() {
        let (_dir, base) = tree(&["w/.agents/skills/s/Plugin.JSON", "case/a"]);
        let insensitive = base.join("case/A").exists();
        let result = check(&base, &["w"], "u");
        assert_eq!(result.is_err(), insensitive, "{result:?}");
    }

    #[test]
    fn anything_unverifiable_refuses() {
        use std::os::unix::fs::PermissionsExt;
        let (_dir, base) = tree(&["w/.agents/skills/"]);
        let locked = base.join("w/.agents/skills");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let result = check(&base, &["w"], "u");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        let error = result.unwrap_err().to_string();
        assert!(
            error.starts_with("cannot check agy discovery in") && error.contains("skills"),
            "{error}"
        );
        let (_dir, base) = tree(&["w/.agents/x/", "w/.gemini/"]);
        std::os::unix::fs::symlink("loop", base.join("w/.agents/loop")).unwrap();
        assert!(
            check(&base, &["w"], "u")
                .unwrap_err()
                .to_string()
                .contains("loop")
        );
        fs::remove_file(base.join("w/.agents/loop")).unwrap();
        let fifo = base.join("w/.gemini/config.json");
        assert!(
            Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        let error = check(&base, &["w"], "u").unwrap_err().to_string();
        assert!(
            error.ends_with("not a regular file of at most 1 MiB"),
            "{error}"
        );
        let (_dir, gemini) = tree(&["config/"]);
        fs::set_permissions(gemini.join("config"), fs::Permissions::from_mode(0o000)).unwrap();
        let result = global_hooks(&gemini);
        fs::set_permissions(gemini.join("config"), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            result
                .unwrap_err()
                .to_string()
                .starts_with("cannot check agy discovery in")
        );
    }
    use std::process::Command;

    #[test]
    fn global_hooks_refuse_and_global_mcp_and_plugins_warn() {
        let (_dir, gemini) = tree(&["config/"]);
        fs::write(gemini.join("config/mcp_config.json"), "").unwrap();
        assert_eq!(global_tools(&gemini, Ok("[]".into())), Vec::<String>::new());
        fs::write(
            gemini.join("config/mcp_config.json"),
            r#"{"mcpServers":{"notes":{},"search":{}}}"#,
        )
        .unwrap();
        fs::create_dir_all(gemini.join("config/plugins/local")).unwrap();
        fs::write(
            gemini.join("config/plugins.json"),
            r#"{"entries":[{"path":"/opt/p"}]}"#,
        )
        .unwrap();
        let warnings = global_tools(&gemini, Ok(r#"[{"name":"builtin"}]"#.into()));
        assert!(
            warnings[0].ends_with("mcp_config.json: notes, search"),
            "{warnings:?}"
        );
        assert_eq!(
            warnings[1],
            "agy cooks load your global plugins: /opt/p, builtin, local"
        );
        fs::write(gemini.join("config/plugins.json"), "{").unwrap();
        let warnings = global_tools(&gemini, Err("exited with 1".into()));
        assert!(
            warnings
                .iter()
                .any(|w| w.starts_with("Can't read ") && w.contains("plugins.json")),
            "{warnings:?}"
        );
        assert!(
            warnings.contains(
                &"Can't list agy's plugins (agy plugin list --json): exited with 1".into()
            )
        );
        assert!(
            global_tools(&gemini, Ok("nope".into()))
                .iter()
                .any(|w| w.starts_with("Can't list agy's plugins"))
        );
        for hooks in ["config/hooks.json", "antigravity-cli/hooks.json"] {
            fs::create_dir_all(gemini.join(hooks).parent().unwrap()).unwrap();
            fs::write(gemini.join(hooks), "{}").unwrap();
            let error = global_hooks(&gemini).unwrap_err().to_string();
            assert!(
                error.starts_with("Refused: agy would run the global hooks in ")
                    && error.contains(hooks),
                "{error}"
            );
            fs::remove_file(gemini.join(hooks)).unwrap();
        }
    }

    #[test]
    fn hook_listing_must_be_exactly_kitchens_rows() {
        let ours: Vec<String> = HOOKS
            .lines()
            .filter(|l| l.ends_with("kitstop"))
            .map(String::from)
            .collect();
        let error = hooks(HOOKS, &ours).unwrap_err().to_string();
        assert!(
            error.contains(
                "(kitchen PreToolUse: /bin/true kitpre; proj SessionStart: /bin/echo projhook)"
            ),
            "{error}"
        );
        hooks(&format!("{}\n", ours[0]), &ours).unwrap();
        let mut more = ours.clone();
        more.push("kitchen\tenabled\tSessionStart\t-\tcommand\t/bin/true kitstop".into());
        assert!(
            hooks(&ours[0], &more)
                .unwrap_err()
                .to_string()
                .starts_with("Can't check agy hooks")
        );
        assert!(
            hooks("", &ours)
                .unwrap_err()
                .to_string()
                .starts_with("Can't check agy hooks")
        );
    }
}
