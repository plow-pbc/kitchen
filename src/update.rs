//! `kitchen update`: replaces this binary with the newest release.
//!
//! Releases are GitHub releases under `RELEASES`. The newest published one's
//! `latest.json`, signed, names it. Each release's files are in
//! `download/<tag>/`: a binary per platform, and `SHA256SUMS` signed with
//! the trusted comment `kitchen <tag>`. Both are checked against `RELEASE_KEY`
//! before anything is done with them. An update writes the new binary beside
//! this one and renames it over it, so the path that kitchens' links name
//! stays the same. Agents run that path straight away, so every running
//! supervisor is then restarted on the new binary; agents keep running.

use anyhow::{Context, Result, bail};
use minisign_verify::{PublicKey, Signature};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    os::unix::{fs::PermissionsExt, io::AsRawFd},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::LazyLock,
    time::{Duration, Instant},
};

const RELEASES: &str = "https://github.com/plow-pbc/kitchen/releases";
const INSTALL: &str =
    "curl -fsSL https://github.com/plow-pbc/kitchen/releases/latest/download/install.sh | sh";

/// The minisign public key (id 4A6D013116C5759E) that releases' `SHA256SUMS` and `latest.json` are
/// signed with: the base64 line of its public key file. Only the release
/// workflows load its secret half.
const RELEASE_KEY: &str = "RWSedcUWMQFtSqUudjZcwrlSNZhdpiJg41KYmGVXvc9oR1B8+ww7f4eF";

/// The newest published release's `latest.json`, under `RELEASES`.
const LATEST: &str = "latest/download/latest.json";

/// This build's number, set by the release workflow; none for a local build.
const BUILD: Option<&str> = option_env!("KITCHEN_BUILD_NUMBER");

static VERSION: LazyLock<String> = LazyLock::new(|| version_of(build().as_deref()));

/// `<cargo version> (<build>)`, or `<cargo version> (local)` for a local build.
pub fn version() -> &'static str {
    &VERSION
}

/// This build's number. Test-host builds take it from `KITCHEN_TEST_BUILD`,
/// so tests can run a stand-in release.
fn build() -> Option<String> {
    #[cfg(feature = "test-host")]
    if let Ok(build) = std::env::var("KITCHEN_TEST_BUILD") {
        return Some(build);
    }
    BUILD.map(str::to_owned)
}

fn version_of(build: Option<&str>) -> String {
    format!(
        "{} ({})",
        env!("CARGO_PKG_VERSION"),
        build.unwrap_or("local")
    )
}

fn tag_of(build: u64) -> String {
    format!("v{}-{build}", env!("CARGO_PKG_VERSION"))
}

#[derive(Deserialize, Debug, PartialEq)]
struct Release {
    tag: String,
    build: u64,
}

/// Where releases come from, and the key they must be signed with.
struct Source {
    url: String,
    key: PublicKey,
}

impl Source {
    fn releases() -> Result<Source> {
        let (url, key) = (RELEASES.to_owned(), RELEASE_KEY.to_owned());
        #[cfg(feature = "test-host")]
        let (url, key) = (
            std::env::var("KITCHEN_TEST_UPDATE_URL").unwrap_or(url),
            std::env::var("KITCHEN_TEST_RELEASE_KEY").unwrap_or(key),
        );
        Ok(Source {
            url,
            key: PublicKey::from_base64(&key)
                .ok()
                .context("this kitchen has no valid release key and cannot check releases")?,
        })
    }

    fn get(&self, path: &str) -> Result<Vec<u8>> {
        let url = format!("{}/{path}", self.url);
        let out = Command::new("curl")
            .args([
                "--fail",
                "--silent",
                "--show-error",
                "--location",
                "--max-time",
                "300",
            ])
            .arg(&url)
            .stdin(Stdio::null())
            .output()
            .with_context(|| format!("could not download {url}: cannot run curl"))?;
        if !out.status.success() {
            bail!(
                "could not download {url}: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(out.stdout)
    }

    /// `path`, once `path.minisig` signs it with the release key and, if
    /// given, carries the trusted comment `comment`.
    fn signed(&self, path: &str, comment: Option<&str>) -> Result<Vec<u8>> {
        let bytes = self.get(path)?;
        let signature = self.get(&format!("{path}.minisig"))?;
        verify(&self.key, &bytes, &signature, comment)
            .with_context(|| format!("{}/{path}", self.url))?;
        Ok(bytes)
    }
}

fn verify(key: &PublicKey, bytes: &[u8], signature: &[u8], comment: Option<&str>) -> Result<()> {
    let signature = std::str::from_utf8(signature)
        .ok()
        .and_then(|text| Signature::decode(text).ok())
        .context("has a signature that cannot be read")?;
    if key.verify(bytes, &signature, false).is_err() {
        bail!("is not signed with kitchen's release key");
    }
    if comment.is_some_and(|comment| signature.trusted_comment() != comment) {
        bail!("is signed for another release");
    }
    Ok(())
}

/// `kitchen update`: replaces the running executable, then restarts the
/// supervisors of the kitchens under `root`. With `restart_only`, the newly
/// installed binary runs only that restart, for the update that installed it.
pub fn run(root: &Path, restart_only: bool) -> Result<Value> {
    let exe = fs::canonicalize(std::env::current_exe()?)
        .context("cannot find this kitchen executable")?;
    if restart_only {
        let (restarted, warnings) = restart_supervisors(root, &exe);
        return Ok(json!({"restarted":restarted,"warnings":warnings}));
    }
    if build()
        .and_then(|build| build.parse::<u64>().ok())
        .is_none()
    {
        bail!(
            "this kitchen is a local build, not a release, so it cannot update itself; install a release with {INSTALL}"
        );
    }
    let mut result = update(&Source::releases()?, &exe)?;
    let (restarted, warnings) = if result["updated"] == true {
        restart_from(root, &exe).with_context(|| {
            format!(
                "kitchen updated from {} to {}",
                result["from"].as_str().unwrap_or_default(),
                result["to"].as_str().unwrap_or_default()
            )
        })?
    } else {
        (Vec::new(), Vec::new())
    };
    result["restarted"] = json!(restarted);
    if !warnings.is_empty() {
        result["warnings"] = json!(warnings);
    }
    Ok(result)
}

fn update(source: &Source, exe: &Path) -> Result<Value> {
    // Held from the check to the rename, so a concurrent update can't put an
    // older build over one that just landed. The build compared is the
    // installed binary's, which such an update may have replaced since this
    // process started.
    let _lock = lock(exe)?;
    let build = installed_build(exe)?;
    let latest = source.signed(LATEST, None)?;
    let latest: Release = serde_json::from_slice(&latest)
        .with_context(|| format!("{}/{LATEST} is not valid", source.url))?;
    let from = tag_of(build);
    if latest.build <= build {
        return Ok(json!({"updated":false,"from":from,"to":from}));
    }
    install(source, &latest, exe)?;
    Ok(json!({"updated":true,"from":from,"to":latest.tag}))
}

/// An exclusive lock on a file beside `exe`, released when dropped. The file
/// stays: removing it would let two updaters lock different files.
fn lock(exe: &Path) -> Result<fs::File> {
    let dir = exe.parent().unwrap_or(Path::new("."));
    let name = exe.file_name().unwrap_or_default().to_string_lossy();
    let path = dir.join(format!(".{name}.update.lock"));
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("cannot open {}", path.display()))?;
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
        bail!(
            "cannot lock {}: {}",
            path.display(),
            std::io::Error::last_os_error()
        );
    }
    Ok(file)
}

/// The build number the binary at `exe` reports with `--version`.
fn installed_build(exe: &Path) -> Result<u64> {
    let out = Command::new(exe)
        .arg("--version")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok();
    out.filter(|out| out.status.success())
        .and_then(|out| {
            let version = String::from_utf8(out.stdout).ok()?;
            let build = version.split_whitespace().last()?;
            build.strip_prefix('(')?.strip_suffix(')')?.parse().ok()
        })
        .with_context(|| {
            format!(
                "cannot read the build of the installed kitchen from {} --version, so it was not replaced; reinstall a release with {INSTALL}",
                exe.display()
            )
        })
}

/// Downloads `release`'s binary for this platform, checks it against the
/// signed `SHA256SUMS`, and renames it over `exe`.
fn install(source: &Source, release: &Release, exe: &Path) -> Result<()> {
    let asset = asset()?;
    let folder = format!("download/{}", release.tag);
    let comment = format!("kitchen {}", release.tag);
    let sums = source.signed(&format!("{folder}/SHA256SUMS"), Some(&comment))?;
    let listed = String::from_utf8_lossy(&sums)
        .lines()
        .find_map(|line| {
            let (hash, file) = line.split_once("  ")?;
            (file == asset).then(|| hash.to_owned())
        })
        .with_context(|| format!("release {} has no {asset}", release.tag))?;
    let binary = source.get(&format!("{folder}/{asset}"))?;
    if format!("{:x}", Sha256::digest(&binary)) != listed {
        bail!(
            "the downloaded {asset} is not the one {}'s SHA256SUMS lists",
            release.tag
        );
    }
    let dir = exe.parent().unwrap_or(Path::new("."));
    let written = (|| -> std::io::Result<()> {
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        file.write_all(&binary)?;
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(0o755))?;
        file.as_file().sync_all()?;
        file.persist(exe).map_err(|err| err.error)?;
        Ok(())
    })();
    written.with_context(|| format!("cannot replace {}", exe.display()))?;
    Ok(())
}

/// The release asset for this platform.
fn asset() -> Result<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Ok("kitchen-darwin-arm64"),
        ("macos", "x86_64") => Ok("kitchen-darwin-x86_64"),
        ("linux", "x86_64") => Ok("kitchen-linux-x86_64"),
        ("linux", "aarch64") => Ok("kitchen-linux-aarch64"),
        (os, arch) => bail!("kitchen has no release for {os} on {arch}"),
    }
}

/// A warning for each Claude agent of the kitchen at `home` that has not checked in on kitchen's
/// delivery mod, or one naming the kitchen if its supervisor gives no status within `window`.
fn check_ins(home: &Path, name: &str, window: Duration) -> Vec<String> {
    let deadline = Instant::now() + window;
    let status = loop {
        match crate::platform::request(home, &crate::protocol::Request::Status { full: false }) {
            Ok(status) => break status,
            Err(err) if Instant::now() >= deadline => {
                return vec![format!(
                    "{name}: its supervisor gave no status, so kitchen couldn't check that its agents can take tickets: {err:#}. See kitchen status"
                )];
            }
            Err(_) => std::thread::sleep(Duration::from_secs(1)),
        }
    };
    let rows = status["agents"].as_array().cloned().unwrap_or_default();
    let claude = rows.iter().filter(|row| row["backend"] == "claude");
    claude
        .filter_map(|row| crate::wait_for_delivery(home, row["name"].as_str()?).err())
        .map(|err| format!("{name}: {err:#}"))
        .collect()
}

/// Has the newly installed `exe` restart the supervisors, so it checks them in its own format,
/// which this older build may not read. If it fails, names each running kitchen it left without
/// a new supervisor.
fn restart_from(root: &Path, exe: &Path) -> Result<(Vec<String>, Vec<String>)> {
    #[derive(Deserialize)]
    struct Pass {
        restarted: Vec<String>,
        warnings: Vec<String>,
    }
    let running: Vec<_> = kitchens(root)
        .into_iter()
        .map(|(home, name)| (crate::platform::supervisor_pids(&home), home, name))
        .filter(|(_, home, _)| crate::platform::supervisor_running(home))
        .collect();
    let failure = match Command::new(exe)
        .args(["update", "--restart-supervisors"])
        .env("KITCHEN_HOME", root)
        .stdin(Stdio::null())
        .output()
    {
        Ok(out) if out.status.success() => match serde_json::from_slice::<Pass>(&out.stdout) {
            Ok(pass) => return Ok((pass.restarted, pass.warnings)),
            Err(err) => format!("its answer is not valid: {err}"),
        },
        Ok(out) => format!(
            "{}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ),
        Err(err) => err.to_string(),
    };
    let left: Vec<_> = running
        .into_iter()
        .filter(|(pids, home, _)| {
            let now = crate::platform::supervisor_pids(home);
            now.is_empty() || now == *pids
        })
        .map(|(_, home, name)| {
            let id = home.file_name().unwrap_or_default().to_string_lossy();
            format!("{name}: stop any `kitchen supervisor` process whose KITCHEN_INSTANCE is {}, then run kitchen --kitchen-id {id} open --resume", home.display())
        })
        .collect();
    bail!(
        "the new binary did not restart the kitchens ({} update --restart-supervisors: {failure}). Not restarted: {}",
        exe.display(),
        if left.is_empty() {
            "none".into()
        } else {
            left.join("; ")
        }
    )
}

/// The kitchens under `root`, sorted by folder, with their names.
fn kitchens(root: &Path) -> Vec<(PathBuf, String)> {
    let Ok(entries) = fs::read_dir(root.join("kitchens")) else {
        return Vec::new();
    };
    let mut homes: Vec<_> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|home| home.join("project.json").exists())
        .collect();
    homes.sort();
    homes
        .into_iter()
        .map(|home| {
            let name = crate::project::read(&home)
                .map(|project| project.name)
                .unwrap_or_else(|_| home.display().to_string());
            (home, name)
        })
        .collect()
}

/// Stops each running supervisor under `root` and starts it again from
/// `exe`. Agents are left running; the new supervisor picks them up from
/// saved state. Every kitchen is restarted before any is checked, so a slow check doesn't leave
/// the rest on the old build. Returns the restarted kitchens' names, and warnings for any that
/// could not be restarted or checked.
fn restart_supervisors(root: &Path, exe: &Path) -> (Vec<String>, Vec<String>) {
    let (mut restarted, mut warnings) = (Vec::new(), Vec::new());
    for (home, name) in kitchens(root) {
        if !crate::platform::supervisor_running(&home) {
            continue;
        }
        // An older supervisor refuses requests in a newer format, so it is found, not asked.
        let pid = match crate::platform::supervisor_pids(&home)[..] {
            [pid] => pid,
            ref found => {
                warnings.push(format!(
                    "{name}: found {} processes that could be its supervisor, so it still runs the old build; stop the `kitchen supervisor` process whose KITCHEN_INSTANCE is {}, then run kitchen open in that kitchen",
                    found.len(),
                    home.display()
                ));
                continue;
            }
        };
        // Ask it to exit, then kill it if it is still holding the lock. Each signal waits until
        // the pid is again proven to be this kitchen's only supervisor.
        let mut proven = true;
        for (signal, wait) in [
            (crate::platform::stop as fn(u32), 5),
            (crate::platform::kill, 2),
        ] {
            if crate::platform::supervisor_pids(&home) != [pid] {
                proven = false;
                break;
            }
            signal(pid);
            let deadline = Instant::now() + Duration::from_secs(wait);
            while crate::platform::supervisor_running(&home) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(50));
            }
            if !crate::platform::supervisor_running(&home) {
                break;
            }
        }
        if !proven && crate::platform::supervisor_running(&home) {
            warnings.push(format!(
                "{name}: process {pid} stopped looking like its supervisor before it exited, so it was not killed and the kitchen still runs the old build; stop the `kitchen supervisor` process whose KITCHEN_INSTANCE is {}, then run kitchen open in that kitchen",
                home.display()
            ));
            continue;
        }
        if crate::platform::supervisor_running(&home) {
            warnings.push(format!("{name}: supervisor did not stop"));
            continue;
        }
        if let Err(err) = crate::ensure_supervisor(&home, exe) {
            warnings.push(format!("{name}: {err:#}"));
            continue;
        }
        restarted.push((home, name));
    }
    for (home, name) in &restarted {
        warnings.extend(check_ins(home, name, Duration::from_secs(60)));
    }
    (
        restarted.into_iter().map(|(_, name)| name).collect(),
        warnings,
    )
}

#[cfg(test)]
mod tests;
