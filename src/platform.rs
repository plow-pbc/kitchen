use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::{
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Write},
    os::unix::{
        fs::symlink,
        io::AsRawFd,
        net::{UnixListener, UnixStream},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

pub fn alive(pid: u32) -> bool {
    unsafe { libc::kill(pid as i32, 0) == 0 }
}
pub fn stop(pid: u32) {
    unsafe {
        libc::kill(pid as i32, libc::SIGTERM);
    }
}
pub fn exec(mut command: Command) -> Result<()> {
    Err(command.exec().into())
}
pub fn detach(command: &mut Command) {
    // The supervisor must outlive the shell that opened the kitchen.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}
pub fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}
pub fn link(binary: &Path, path: &Path) -> Result<()> {
    if path.exists() || path.is_symlink() {
        fs::remove_file(path)?;
    }
    symlink(binary, path)?;
    Ok(())
}
pub fn atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
    fs::write(&tmp, bytes)?;
    fs::rename(tmp, path)?;
    Ok(())
}
pub fn request(home: &Path, request: &Value) -> Result<Value> {
    request_timeout(home, request, Duration::from_secs(20))
}
pub fn request_timeout(home: &Path, request: &Value, timeout: Duration) -> Result<Value> {
    let mut stream = UnixStream::connect(home.join("control.sock"))
        .context("supervisor unavailable; run kitchen open")?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout.min(Duration::from_secs(5))))?;
    serde_json::to_writer(&mut stream, request)?;
    stream.write_all(b"\n")?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line)?;
    let response: Value = serde_json::from_str(&line)?;
    if let Some(error) = response.get("error") {
        bail!("{}", error.as_str().unwrap_or("request failed"));
    }
    Ok(response)
}
pub fn send(path: &Path, frame: &Value) -> Result<()> {
    let mut stream = UnixStream::connect(path)?;
    stream.set_write_timeout(Some(Duration::from_secs(3)))?;
    serde_json::to_writer(&mut stream, frame)?;
    stream.write_all(b"\n")?;
    Ok(())
}

// The lock owns the endpoint's whole lifetime, including stale-file removal.
pub struct Endpoint {
    pub listener: UnixListener,
    path: PathBuf,
    _lock: File,
}
impl Endpoint {
    pub fn bind(home: &Path) -> Result<Self> {
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(home.join("supervisor.lock"))?;
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            bail!("supervisor already running");
        }
        let path = home.join("control.sock");
        if path.exists() {
            fs::remove_file(&path)?;
        }
        let listener = UnixListener::bind(&path)?;
        listener.set_nonblocking(true)?;
        Ok(Self {
            listener,
            path,
            _lock: lock,
        })
    }
}
impl Drop for Endpoint {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
        // A concurrently spawning child can hold an inherited descriptor until exec.
        unsafe {
            libc::flock(self._lock.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

// Launch scripts contain the caller's environment, so keep them owner-readable.
pub fn private_write(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(bytes)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn endpoint_lock_and_stale_cleanup() {
        let home = tempfile::tempdir_in("/tmp").unwrap();
        let first = Endpoint::bind(home.path()).unwrap();
        assert!(Endpoint::bind(home.path()).is_err());
        assert!(UnixStream::connect(home.path().join("control.sock")).is_ok());
        let inherited = first._lock.try_clone().unwrap();
        drop(first);
        assert!(!home.path().join("control.sock").exists());
        let stale = UnixListener::bind(home.path().join("control.sock")).unwrap();
        drop(stale);
        let restarted = Endpoint::bind(home.path()).unwrap();
        drop(inherited);
        drop(restarted);
        assert!(!home.path().join("control.sock").exists());
    }
    #[test]
    fn owning_process_rejects_nested_clone() {
        if let Ok(owner) = std::env::var("KITCHEN_TEST_OWNER") {
            assert!(!owned_hook(std::process::id(), owner.parse().unwrap()));
            return;
        }
        assert!(owned_hook(std::process::id(), std::process::id()));
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "platform::tests::owning_process_rejects_nested_clone",
            ])
            .env("KITCHEN_TEST_OWNER", std::process::id().to_string())
            .status()
            .unwrap();
        assert!(status.success());
    }
    #[test]
    fn mismatched_process_start_cannot_signal_live_pid() {
        let current = Process::capture(std::process::id()).unwrap();
        assert!(current.alive());
        let wrong = Process {
            pid: current.pid,
            started: current.started + 1,
        };
        assert!(!wrong.alive());
        wrong.stop();
        assert!(current.alive());
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Process {
    pub pid: u32,
    pub started: u64,
}
impl Process {
    pub fn capture(pid: u32) -> Result<Self> {
        Ok(Self {
            pid,
            started: process_start(pid).context("process start time unavailable")?,
        })
    }
    pub fn alive(&self) -> bool {
        process_start(self.pid) == Some(self.started) && alive(self.pid)
    }
    pub fn stop(&self) {
        if self.alive() {
            stop(self.pid);
        }
    }
}
#[cfg(target_os = "macos")]
fn process_start(pid: u32) -> Option<u64> {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
    let read = unsafe {
        libc::proc_pidinfo(
            pid as i32,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if read != size {
        return None;
    }
    let info = unsafe { info.assume_init() };
    Some(info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec)
}
#[cfg(target_os = "linux")]
fn process_start(pid: u32) -> Option<u64> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    stat.rsplit_once(')')?
        .1
        .split_whitespace()
        .nth(19)?
        .parse()
        .ok()
}

pub fn parent_pid() -> u32 {
    unsafe { libc::getppid() as u32 }
}

// A nested agent shares the launch environment but is the closest matching executable.
pub fn owned_hook(mut parent: u32, owner: u32) -> bool {
    let Some(executable) = process_path(owner) else {
        return false;
    };
    while parent > 1 {
        if process_path(parent).as_ref() == Some(&executable) {
            return parent == owner;
        }
        let Some(next) = process_parent(parent) else {
            return false;
        };
        if next == parent {
            return false;
        }
        parent = next;
    }
    false
}
#[cfg(target_os = "macos")]
fn process_path(pid: u32) -> Option<PathBuf> {
    let mut bytes = vec![0u8; 4096];
    let n =
        unsafe { libc::proc_pidpath(pid as i32, bytes.as_mut_ptr().cast(), bytes.len() as u32) };
    if n <= 0 {
        return None;
    }
    bytes.truncate(bytes.iter().position(|b| *b == 0).unwrap_or(n as usize));
    use std::os::unix::ffi::OsStringExt;
    Some(std::ffi::OsString::from_vec(bytes).into())
}
#[cfg(target_os = "macos")]
fn process_parent(pid: u32) -> Option<u32> {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
    if unsafe {
        libc::proc_pidinfo(
            pid as i32,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    } != size
    {
        return None;
    }
    Some(unsafe { info.assume_init() }.pbi_ppid)
}
#[cfg(target_os = "linux")]
fn process_path(pid: u32) -> Option<PathBuf> {
    fs::read_link(format!("/proc/{pid}/exe")).ok()
}
#[cfg(target_os = "linux")]
fn process_parent(pid: u32) -> Option<u32> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    stat.rsplit_once(')')?
        .1
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()
}

pub type CodexSocket = tungstenite::WebSocket<UnixStream>;
pub fn codex_socket(path: &Path) -> Result<CodexSocket> {
    let stream = UnixStream::connect(path)
        .context("Codex control socket unavailable; check codex app-server daemon start")?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let (socket, _) = tungstenite::client("ws://localhost/", stream)?;
    Ok(socket)
}
