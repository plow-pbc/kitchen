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
    let mut stream = UnixStream::connect(home.join("control.sock"))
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
        let path = home.join("control.sock");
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
        let home = tempfile::tempdir_in("/tmp").unwrap();
        let first = Endpoint::bind(home.path()).unwrap();
        let identity = fs::metadata(home.path().join("control.sock"))
            .unwrap()
            .ino();
        assert!(Endpoint::bind(home.path()).is_err());
        assert_eq!(
            fs::metadata(home.path().join("control.sock"))
                .unwrap()
                .ino(),
            identity
        );
        fs::remove_file(home.path().join("control.sock")).unwrap();
        let replacement = UnixListener::bind(home.path().join("control.sock")).unwrap();
        drop(first);
        assert!(home.path().join("control.sock").exists());
        drop(replacement);
        let restarted = Endpoint::bind(home.path()).unwrap();
        drop(restarted);
        assert!(!home.path().join("control.sock").exists());
    }
}
