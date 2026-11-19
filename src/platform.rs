use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::{
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Write},
    os::unix::{
        fs::{MetadataExt, symlink},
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
    let mut stream = UnixStream::connect(crate::runtime::socket_path(home, "control.sock")?)
        .context("supervisor unavailable; run kitchen open")?;
    stream.set_read_timeout(Some(Duration::from_secs(20)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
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
    crate::runtime::validate(path)?;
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
    identity: (u64, u64, i64, i64),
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
        let path = crate::runtime::socket_path(home, "control.sock")?;
        if path.exists() {
            fs::remove_file(&path)?;
        }
        let listener = UnixListener::bind(&path)?;
        listener.set_nonblocking(true)?;
        let meta = fs::metadata(&path)?;
        Ok(Self {
            listener,
            path,
            identity: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
            _lock: lock,
        })
    }
}
impl Drop for Endpoint {
    fn drop(&mut self) {
        if fs::metadata(&self.path)
            .is_ok_and(|m| (m.dev(), m.ino(), m.ctime(), m.ctime_nsec()) == self.identity)
        {
            let _ = fs::remove_file(&self.path);
        }
        // A child may inherit the lock descriptor before exec.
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
    fn endpoint_lock_and_replacement_cleanup() {
        let home = tempfile::tempdir_in(
            std::env::var_os("KITCHEN_HOME").unwrap_or_else(|| std::env::temp_dir().into()),
        )
        .unwrap();
        let first = Endpoint::bind(home.path()).unwrap();
        let identity =
            fs::metadata(crate::runtime::socket_path(home.path(), "control.sock").unwrap())
                .unwrap()
                .ino();
        assert!(Endpoint::bind(home.path()).is_err());
        assert_eq!(
            fs::metadata(crate::runtime::socket_path(home.path(), "control.sock").unwrap())
                .unwrap()
                .ino(),
            identity
        );
        fs::remove_file(crate::runtime::socket_path(home.path(), "control.sock").unwrap()).unwrap();
        let replacement =
            UnixListener::bind(crate::runtime::socket_path(home.path(), "control.sock").unwrap())
                .unwrap();
        drop(first);
        assert!(
            crate::runtime::socket_path(home.path(), "control.sock")
                .unwrap()
                .exists()
        );
        drop(replacement);
        let restarted = Endpoint::bind(home.path()).unwrap();
        drop(restarted);
        assert!(
            !crate::runtime::socket_path(home.path(), "control.sock")
                .unwrap()
                .exists()
        );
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
    if info.pbi_status == libc::SZOMB {
        return None;
    }
    Some(info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec)
}
#[cfg(target_os = "linux")]
fn process_start(pid: u32) -> Option<u64> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    if stat.rsplit_once(')')?.1.split_whitespace().next() == Some("Z") {
        return None;
    }
    stat.rsplit_once(')')?
        .1
        .split_whitespace()
        .nth(19)?
        .parse()
        .ok()
}

static TERMINATING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

extern "C" fn request_termination(_: libc::c_int) {
    TERMINATING.store(true, std::sync::atomic::Ordering::Relaxed);
}

pub fn watch_termination() -> Result<()> {
    for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        if unsafe {
            libc::signal(
                signal,
                request_termination as *const () as libc::sighandler_t,
            )
        } == libc::SIG_ERR
        {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    Ok(())
}

pub fn termination_requested() -> bool {
    TERMINATING.load(std::sync::atomic::Ordering::Relaxed)
}
