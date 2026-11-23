use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{Read, Write},
    path::PathBuf,
    process::{Command, Stdio},
};

pub fn user_command() -> Option<String> {
    let path = PathBuf::from(env::var_os("CLAUDE_CONFIG_DIR").unwrap_or_else(|| {
        PathBuf::from(env::var_os("HOME").unwrap_or_default())
            .join(".claude")
            .into_os_string()
    }))
    .join("settings.json");
    let settings: Value = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    (settings["statusLine"]["type"] == "command")
        .then(|| settings["statusLine"]["command"].as_str().map(String::from))
        .flatten()
}

fn segment(state: &Value, name: &str) -> Result<String> {
    let kitchen = state["kitchen"]["name"]
        .as_str()
        .context("missing kitchen")?;
    let agents = state["agents"].as_array().context("missing agents")?;
    if name == "sous" {
        let cooks: Vec<_> = agents
            .iter()
            .filter(|a| a["agent"]["name"] != "sous" && a["alive"] == true)
            .collect();
        let busy = cooks.iter().filter(|a| a["agent"]["busy"] == true).count();
        let unread = state["reports"]
            .as_array()
            .context("missing reports")?
            .iter()
            .filter(|r| r["acknowledged"] != true)
            .count();
        Ok(format!(
            "{kitchen} | cooks {busy}/{} | unread {unread}",
            cooks.len()
        ))
    } else {
        let agent = &agents
            .iter()
            .find(|a| a["agent"]["name"] == name)
            .context("unknown cook")?["agent"];
        let role = agent["role"].as_str().context("missing role")?;
        let ticket = agent["active"].as_str().unwrap_or("idle");
        Ok(format!(
            "{kitchen}/{name} | {role} | {}",
            &ticket[..ticket.len().min(8)]
        ))
    }
}

/// Whether a status-line call may speak for `execution`. An agy cook's counts only from its own
/// pane's process and in its own folder; other backends keep trusting their environment. The
/// cook is found by the folder the write would land in, and with no readable state nothing
/// counts, since it could be an agy cook's.
fn owned(home: &std::path::Path, execution: &str, payload: &Value) -> bool {
    let state = fs::read(home.join("state.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok());
    let Some(state) =
        state.and_then(|v| crate::protocol::read::<crate::state::State>(v, "state file").ok())
    else {
        return false;
    };
    let folder = |execution: &str| fs::canonicalize(home.join("agents").join(execution)).ok();
    let target = folder(execution);
    let Some(a) = state
        .agents
        .values()
        .filter(|a| a.execution == execution || target.is_some() && folder(&a.execution) == target)
        .find(|a| a.backend == crate::session::Backend::Agy)
    else {
        return true;
    };
    payload["cwd"].as_str().map(std::path::Path::new) == Some(a.cwd.as_path())
        && crate::supervisor::host(home)
            .is_ok_and(|host| a.handle.owns_hook(&*host, crate::platform::parent_pid()))
}

pub fn run() -> Result<()> {
    if env::var_os("KITCHEN_STATUSLINE_RUNNING").is_some() {
        return Ok(());
    }
    let home = PathBuf::from(env::var("KITCHEN_INSTANCE")?);
    let name = env::var("KITCHEN_AGENT")?;
    let mut input = Vec::new();
    std::io::stdin().read_to_end(&mut input)?;
    if let Ok(payload) = serde_json::from_slice::<Value>(&input)
        && let Some(percent) = payload["context_window"]["used_percentage"].as_f64()
        && let Ok(execution) = env::var("KITCHEN_EXECUTION")
        && owned(&home, &execution, &payload)
    {
        let _ = crate::platform::atomic(
            &home.join("agents").join(execution).join("context.json"),
            &serde_json::to_vec(&json!({"percent":percent}))?,
        );
    }
    let mut prefix = String::new();
    if let Ok(command) = env::var("KITCHEN_USER_STATUSLINE") {
        let mut child = Command::new("/bin/sh")
            .args(["-c", &command])
            .env("KITCHEN_STATUSLINE_RUNNING", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        child
            .stdin
            .take()
            .context("statusline stdin")?
            .write_all(&input)?;
        let output = child.wait_with_output()?;
        // Some statuslines end with a false optional-segment test after printing a valid line.
        if !output.status.success() && output.stdout.is_empty() {
            return Ok(());
        }
        prefix = String::from_utf8(output.stdout)?.trim_end().to_owned();
    }
    let suffix = crate::platform::request_timeout(
        &home,
        &crate::protocol::Request::Statusline,
        std::time::Duration::from_millis(200),
    )
    .and_then(|state| segment(&state, &name))
    .unwrap_or_default();
    let line = [prefix, suffix]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" | ");
    if !line.is_empty() {
        println!("{line}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn an_agy_status_line_counts_only_from_its_own_pane_and_folder() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let state = json!({"version":2,"agents":{"gem":{"name":"gem","role":"eng","cwd":"/w","execution":"e1","backend":"agy","handle":{"Hosted":"%1:1"},"socket":null,"ready":true,"busy":false,"prompt":null,"active":null}},"tickets":[],"reports":[]});
        fs::write(home.join("state.json"), state.to_string()).unwrap();
        // This test process is no pane's child, so even the right folder is refused.
        assert!(!owned(home, "e1", &json!({"cwd":"/w"})));
        assert!(!owned(home, "e1", &json!({"cwd":"/elsewhere"})));
        assert!(owned(home, "other", &json!({})));
        // An execution that names the agy cook's folder another way is still the agy cook's.
        fs::create_dir_all(home.join("agents/e1")).unwrap();
        std::os::unix::fs::symlink(home.join("agents/e1"), home.join("agents/e2")).unwrap();
        for execution in ["other/../e1", "e2"] {
            fs::create_dir_all(home.join("agents/other")).unwrap();
            assert!(!owned(home, execution, &json!({"cwd":"/w"})), "{execution}");
        }
        // A Claude cook whose folder is the agy cook's doesn't speak for it.
        let mut state = state;
        state["agents"]["cl"] = json!({"name":"cl","role":"eng","cwd":"/w","execution":"c1","handle":{"Hosted":"%2:2"},"socket":null,"ready":true,"busy":false,"prompt":null,"active":null});
        fs::write(home.join("state.json"), state.to_string()).unwrap();
        std::os::unix::fs::symlink(home.join("agents/e1"), home.join("agents/c1")).unwrap();
        assert!(!owned(home, "c1", &json!({"cwd":"/w"})));
    }
    #[test]
    fn sous_and_cook_segments() {
        let state = json!({"kitchen":{"name":"demo"},"agents":[{"alive":true,"agent":{"name":"sous"}},{"alive":true,"agent":{"name":"eng","role":"eng","busy":true,"active":"12345678-rest"}},{"alive":false,"agent":{"name":"old","busy":true}}],"reports":[{"acknowledged":false},{"acknowledged":true}]});
        assert_eq!(
            segment(&state, "sous").unwrap(),
            "demo | cooks 1/1 | unread 1"
        );
        assert_eq!(segment(&state, "eng").unwrap(), "demo/eng | eng | 12345678");
    }
}
