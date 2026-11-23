use anyhow::{Context, Result, bail};
use std::{
    fs,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
};

pub fn socket_path(home: &Path, name: &str) -> Result<PathBuf> {
    let home = fs::canonicalize(home)
        .with_context(|| format!("cannot resolve kitchen directory: {}", home.display()))?;
    // SAFETY: geteuid takes no arguments, touches no memory we own, and cannot fail.
    let uid = unsafe { libc::geteuid() };
    #[cfg(test)]
    let root = test_runtime();
    #[cfg(not(test))]
    let root = std::env::var_os("KITCHEN_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(format!("/tmp/kitchen-{uid}")));
    if !root.is_absolute() {
        bail!(
            "socket runtime directory must be absolute: {}",
            root.display()
        );
    }
    let path = root.join(socket_name(&home, name));
    validate(&path)?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&root)
        .with_context(|| format!("cannot create socket runtime directory: {}", root.display()))?;
    let metadata = fs::symlink_metadata(&root).with_context(|| {
        format!(
            "cannot inspect socket runtime directory: {}",
            root.display()
        )
    })?;
    if !metadata.is_dir() || metadata.uid() != uid || metadata.mode() & 0o077 != 0 {
        bail!(
            "socket runtime directory must be owned by the current user with mode 0700: {}",
            root.display()
        );
    }
    Ok(path)
}

fn socket_name(home: &Path, name: &str) -> String {
    format!("{}-{name}", path_id(home))
}

pub fn path_id(path: &Path) -> String {
    // FNV-1a over path bytes keeps identifiers stable across compiler releases.
    let hash = path
        .as_os_str()
        .as_encoded_bytes()
        .iter()
        .fold(0xcbf29ce484222325u64, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x100000001b3)
        });
    format!("{hash:016x}")
}

pub fn validate(path: &Path) -> Result<()> {
    // sun_path is the struct's last field, so it runs from its offset to the end. One byte is
    // reserved for the terminating NUL.
    let maximum = std::mem::size_of::<libc::sockaddr_un>()
        - std::mem::offset_of!(libc::sockaddr_un, sun_path)
        - 1;
    let length = path.as_os_str().as_encoded_bytes().len();
    if length > maximum {
        bail!(
            "socket path is too long ({length} bytes; maximum {maximum}): {}. Set KITCHEN_RUNTIME_DIR to a shorter private directory",
            path.display()
        );
    }
    Ok(())
}

/// Each test thread's socket folder. It sits in `/tmp` whatever `KITCHEN_HOME` says, so a test
/// never puts sockets in a real kitchen home, and socket paths stay short.
#[cfg(test)]
pub fn test_runtime() -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    thread_local! {
        static DIRECTORY: tempfile::TempDir = tempfile::Builder::new()
            .prefix("kr-")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")
            .unwrap();
    }
    DIRECTORY.with(|directory| directory.path().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn test_runtime_removes_abandoned_sockets() {
        let root = std::thread::spawn(|| {
            let root = test_runtime();
            let socket = root.join("abandoned.sock");
            let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
            drop(listener);
            assert!(socket.exists());
            root
        })
        .join()
        .unwrap();
        assert!(!root.exists());
    }
    #[test]
    fn socket_name_is_stable() {
        assert_eq!(
            socket_name(Path::new("/example/kitchen"), "control.sock"),
            "1c69126c541d6a37-control.sock"
        );
    }
    #[test]
    fn oversized_socket_error_names_the_path() {
        let path = PathBuf::from(format!("/{}", "x".repeat(108)));
        let error = validate(&path).unwrap_err().to_string();
        assert!(error.contains(&path.display().to_string()));
        assert!(error.contains("socket path is too long"));
    }
}
