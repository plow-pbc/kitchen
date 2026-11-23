use crate::protocol::Request;
use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::{
    env,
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

// kill reads 0 as our own process group and negative values as other groups or every process,
// so only a positive pid names a single process.
fn signal_target(pid: u32) -> Option<libc::pid_t> {
    libc::pid_t::try_from(pid).ok().filter(|pid| *pid > 0)
}
pub fn alive(pid: u32) -> bool {
    signal_target(pid).is_some_and(|pid| {
        // SAFETY: kill takes plain integers and touches no memory; signal 0 only checks the pid.
        unsafe { libc::kill(pid, 0) == 0 }
    })
}
pub fn stop(pid: u32) {
    if let Some(pid) = signal_target(pid) {
        // SAFETY: kill takes plain integers and touches no memory; failure is only returned.
        unsafe {
            libc::kill(pid, libc::SIGTERM);
        }
    }
}
pub fn kill(pid: u32) {
    if let Some(pid) = signal_target(pid) {
        // SAFETY: kill takes plain integers and touches no memory; failure is only returned.
        unsafe {
            libc::kill(pid, libc::SIGKILL);
        }
    }
}
/// Opens explainer `link` in the desktop's web browser, never in whatever app a file type
/// opens with: on macOS through the app that handles https links, elsewhere through the
/// browser `browser_command` names. The link is checked again here, as it is about to open.
pub fn open_page(link: &str) -> Result<()> {
    let url = page_url(link)?;
    let mut command = if cfg!(target_os = "macos") {
        let mut command = Command::new("open");
        command.args(["-b", &default_browser()]).arg(&url);
        command
    } else {
        let browser = env::var("BROWSER").ok();
        let argv = browser_command(browser.as_deref(), &url, on_path).context(
            "no web browser found to open the explainer; set BROWSER to one, such as firefox",
        )?;
        let mut command = Command::new(&argv[0]);
        command.args(&argv[1..]);
        command
    };
    let status = command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map_err(|error| anyhow::anyhow!("could not start the browser: {error}"))?;
    if !status.success() {
        anyhow::bail!("the browser could not open {url}");
    }
    Ok(())
}

/// The URL a browser opens for explainer `link`: an http(s) URL with a host, as given, or a
/// `file://` URL for an existing local `.html` or `.htm` file named by its absolute path.
fn page_url(link: &str) -> Result<String> {
    if link
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() && c != ' ')
    {
        anyhow::bail!("an explainer link has no control characters or line breaks");
    }
    if let Some(rest) = link
        .strip_prefix("https://")
        .or_else(|| link.strip_prefix("http://"))
    {
        let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
        if host.is_empty() || link.contains(' ') {
            anyhow::bail!(
                "Refused: pass an existing HTML file or a full https:// or http:// URL, not {link}."
            );
        }
        return Ok(link.to_owned());
    }
    let not_a_page = || {
        anyhow::anyhow!(
            "Refused: pass an existing HTML file or a full https:// or http:// URL, not {link}."
        )
    };
    if !std::path::Path::new(link).is_absolute() {
        return Err(not_a_page());
    }
    // What opens is what the link resolves to, so that is what must be an HTML file.
    let path = fs::canonicalize(link)
        .map_err(|error| {
            anyhow::anyhow!(
                "Refused: pass an existing HTML file or a full https:// or http:// URL; {link} can't be read: {error}."
            )
        })?;
    let html = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("html") || e.eq_ignore_ascii_case("htm"));
    if !html || !fs::metadata(&path).is_ok_and(|m| m.is_file()) {
        return Err(not_a_page());
    }
    Ok(format!("file://{}", url_path(&path.to_string_lossy())))
}

/// The command that opens `url` in a web browser outside macOS: the first of `BROWSER`'s
/// commands (its `%s` standing for the URL, else the URL added last), else `x-www-browser` or
/// `sensible-browser` when `on_path` finds one. Never a generic opener, which would hand a
/// file to whatever app its type opens with.
fn browser_command(
    browser: Option<&str>,
    url: &str,
    on_path: impl Fn(&str) -> bool,
) -> Option<Vec<String>> {
    if let Some(first) = browser.and_then(|b| b.split(':').map(str::trim).find(|b| !b.is_empty())) {
        let mut argv: Vec<String> = first.split_whitespace().map(String::from).collect();
        if argv.iter().any(|a| a.contains("%s")) {
            argv.iter_mut().for_each(|a| *a = a.replace("%s", url));
        } else {
            argv.push(url.into());
        }
        return Some(argv);
    }
    ["x-www-browser", "sensible-browser"]
        .into_iter()
        .find(|b| on_path(b))
        .map(|b| vec![b.to_owned(), url.to_owned()])
}

/// Whether an executable named `name` is on `PATH`.
fn on_path(name: &str) -> bool {
    env::var_os("PATH").is_some_and(|path| {
        env::split_paths(&path).any(|dir| {
            fs::metadata(dir.join(name)).is_ok_and(|m| {
                use std::os::unix::fs::PermissionsExt;
                m.is_file() && m.permissions().mode() & 0o111 != 0
            })
        })
    })
}

/// `path` with every byte a URL path can't hold as itself written as `%XX`.
fn url_path(path: &str) -> String {
    path.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'.' | b'_' | b'~' => {
                char::from(b).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// The bundle ID of the app macOS opens https links with, Safari when none is set.
fn default_browser() -> String {
    let prefs = account_home()
        .unwrap_or_default()
        .join("Library/Preferences/com.apple.LaunchServices/com.apple.launchservices.secure.plist");
    Command::new("plutil")
        .args(["-convert", "json", "-o", "-"])
        .arg(&prefs)
        .output()
        .ok()
        .and_then(|out| serde_json::from_slice::<serde_json::Value>(&out.stdout).ok())
        .and_then(|prefs| {
            prefs["LSHandlers"]
                .as_array()?
                .iter()
                .find(|h| h["LSHandlerURLScheme"] == "https")?["LSHandlerRoleAll"]
                .as_str()
                .map(String::from)
        })
        .unwrap_or_else(|| "com.apple.Safari".into())
}

pub fn exec(mut command: Command) -> Result<()> {
    Err(command.exec().into())
}
pub fn detach(command: &mut Command) {
    // The supervisor must outlive the shell that opened the kitchen.
    // SAFETY: the hook runs in the forked child before exec, so it may only make
    // async-signal-safe calls. setsid and reading errno are; nothing allocates or takes a lock.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}
/// The home folder the user database records for this process's user, independent of `$HOME`.
pub fn account_home() -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let mut buffer = vec![0 as libc::c_char; 16 * 1024];
    let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
    let mut found = std::ptr::null_mut();
    // SAFETY: every pointer refers to live storage of the size passed alongside it.
    let status = unsafe {
        libc::getpwuid_r(
            libc::geteuid(),
            &mut entry,
            buffer.as_mut_ptr(),
            buffer.len(),
            &mut found,
        )
    };
    if status != 0 || found.is_null() || entry.pw_dir.is_null() {
        return None;
    }
    // SAFETY: getpwuid_r succeeded, so pw_dir points to a NUL-terminated string inside `buffer`.
    let dir = unsafe { std::ffi::CStr::from_ptr(entry.pw_dir) };
    let dir = PathBuf::from(std::ffi::OsStr::from_bytes(dir.to_bytes()));
    dir.is_absolute().then_some(dir)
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
pub fn request(home: &Path, request: &Request) -> Result<Value> {
    request_timeout(home, request, Duration::from_secs(20))
}
pub fn request_timeout(home: &Path, request: &Request, timeout: Duration) -> Result<Value> {
    crate::protocol::decode_response(&exchange(home, request, timeout)?)
}
/// Whether a supervisor answers on `home`'s socket, whatever its format version. A supervisor
/// newer than this binary answers with a line this binary refuses to read, but it is running.
pub fn answers(home: &Path) -> bool {
    exchange(home, &Request::Wake, Duration::from_secs(5)).is_ok_and(|line| !line.is_empty())
}
fn exchange(home: &Path, request: &Request, timeout: Duration) -> Result<String> {
    let mut stream = match UnixStream::connect(crate::runtime::socket_path(home, "control.sock")?) {
        Ok(stream) => stream,
        // No socket, or one left by a supervisor that died: the kitchen is simply not open.
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            ) =>
        {
            bail!(not_open(home))
        }
        Err(error) => return Err(anyhow::Error::new(error).context(not_open(home))),
    };
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout.min(Duration::from_secs(5))))?;
    let mut sent = serde_json::to_vec(&crate::protocol::stamp(request)?)?;
    sent.push(b'\n');
    // The supervisor stops reading past its limit, so the rest of the write would break the
    // pipe before its refusal could be read.
    if sent.len() > crate::protocol::MAX_REQUEST {
        bail!("request too large (limit 1 MiB)");
    }
    stream.write_all(&sent)?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line)?;
    Ok(line)
}
/// Why a request found no supervisor; `--kitchen` can target another kitchen, so it names the
/// one that is down.
fn not_open(home: &Path) -> String {
    // A kitchen that stopped without closing still has its agents saved.
    let saved = fs::read(home.join("state.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .and_then(|value| crate::protocol::read::<crate::state::State>(value, "state file").ok())
        .is_some_and(|state| !state.agents.is_empty());
    let open = if saved { "open --resume" } else { "open" };
    match &crate::project::read(home) {
        // A removed worktree is reopened by its NAME from the tree it came from.
        Ok(project)
            if !project.cwd.exists()
                && let Some(source) = &project.source
                && let Some(name) = crate::project::worktree_name(source, &project.cwd) =>
        {
            format!(
                "supervisor unavailable: kitchen {} is not open; run kitchen {open} {name} in {}",
                project.name,
                source.display()
            )
        }
        Ok(project) => format!(
            "supervisor unavailable: kitchen {} is not open; run kitchen {open} in {}",
            project.name,
            project.cwd.display()
        ),
        Err(_) => format!(
            "supervisor unavailable: kitchen {} is not open; run kitchen open",
            home.display()
        ),
    }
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
    _lock: File,
    _kitchen_lock: KitchenLock,
}
impl Endpoint {
    /// The lock's descriptor, for a test stand-in that hands the lock to another program.
    #[cfg(feature = "test-host")]
    pub fn lock_fd(&self) -> std::os::fd::RawFd {
        self._lock.as_raw_fd()
    }
    /// Binds the control socket for kitchen `home`, whose lifecycle lock the caller holds.
    pub fn bind(home: &Path, kitchen_lock: KitchenLock) -> Result<Self> {
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(home.join("supervisor.lock"))?;
        if !try_lock(&lock) {
            bail!("supervisor already running");
        }
        let path = crate::runtime::socket_path(home, "control.sock")?;
        if path.exists() {
            fs::remove_file(&path)?;
        }
        let listener = UnixListener::bind(&path)?;
        listener.set_nonblocking(true)?;
        Ok(Self {
            listener,
            path,
            _lock: lock,
            _kitchen_lock: kitchen_lock,
        })
    }
}
/// A kitchen's lifecycle lock, held while a supervisor runs, while open writes the kitchen's
/// files, and while close deletes them, so none of these overlap. Its file lives outside the
/// kitchen folder to outlast the folder's deletion, and its descriptor closes on exec.
pub struct KitchenLock(File);
impl Drop for KitchenLock {
    fn drop(&mut self) {
        unlock(&self.0);
    }
}
/// Takes kitchen `home`'s lifecycle lock, waiting up to `wait` for its holder to finish.
pub fn lock_kitchen(home: &Path, wait: Duration) -> Result<KitchenLock> {
    let file = kitchen_lock(home)?;
    let deadline = std::time::Instant::now() + wait;
    while !try_lock(&file) {
        if std::time::Instant::now() >= deadline {
            bail!(
                "kitchen {} is busy: its supervisor is running, or another kitchen open or close is using it",
                home.display()
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(KitchenLock(file))
}
/// The lock file for kitchen `home`, at `<root>/locks/<id>.lock`. Lock files are left in place:
/// removing one would let two processes lock different files of the same name.
fn kitchen_lock(home: &Path) -> Result<File> {
    let id = home.file_name().context("invalid kitchen home")?;
    let locks = home
        .parent()
        .and_then(Path::parent)
        .context("invalid kitchen home")?
        .join("locks");
    fs::create_dir_all(&locks)?;
    let mut name = id.to_owned();
    name.push(".lock");
    Ok(OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(locks.join(name))?)
}
/// Takes `file`'s exclusive lock without waiting.
fn try_lock(file: &File) -> bool {
    // SAFETY: the descriptor belongs to `file`, which outlives the call.
    unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0 }
}
/// Releases `file`'s lock now. Closing alone may not: a child forked meanwhile shares the lock
/// until it execs.
fn unlock(file: &File) {
    // SAFETY: the descriptor belongs to `file`, which outlives the call.
    unsafe {
        libc::flock(file.as_raw_fd(), libc::LOCK_UN);
    }
}
/// Takes `home`'s supervisor lock, the one supervisors of every build hold until they exit, or
/// returns None while one holds it.
pub fn lock_supervisor(home: &Path) -> Result<Option<KitchenLock>> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(home.join("supervisor.lock"))?;
    Ok(try_lock(&file).then_some(KitchenLock(file)))
}
/// Whether a supervisor holds `home`'s lock; it holds it until it exits.
pub fn supervisor_running(home: &Path) -> bool {
    let Ok(lock) = File::open(home.join("supervisor.lock")) else {
        return false;
    };
    let free = try_lock(&lock);
    unlock(&lock);
    !free
}
/// The processes that are provably `home`'s supervisor: a `kitchen supervisor` command whose
/// KITCHEN_INSTANCE is `home`, as kitchen starts every supervisor. Nothing in the lock file or the
/// list of processes holding it open is trusted, since either can name an unrelated process.
pub fn supervisor_pids(home: &Path) -> Vec<u32> {
    let Ok(home) = fs::canonicalize(home) else {
        return Vec::new();
    };
    processes()
        .into_iter()
        .filter(|(pid, argv, env)| {
            *pid != std::process::id()
                && is_supervisor_command(argv)
                && instances(env).any(|instance| instance == home)
        })
        .map(|(pid, _, _)| pid)
        .collect()
}
/// The canonical KITCHEN_INSTANCE folders in `env`, whose variables are separated by
/// ENV_SEPARATOR. Where that is a space a value may contain it too, so the value is the longest
/// text up to a separator that names an existing folder.
fn instances(env: &str) -> impl Iterator<Item = PathBuf> + '_ {
    const NAME: &str = "KITCHEN_INSTANCE=";
    env.match_indices(NAME)
        .filter(move |(at, _)| *at == 0 || env[..*at].ends_with(ENV_SEPARATOR))
        .filter_map(move |(at, _)| {
            let rest = &env[at + NAME.len()..];
            let ends = rest.match_indices(ENV_SEPARATOR).map(|(end, _)| end);
            ends.chain(std::iter::once(rest.len()))
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .find_map(|end| fs::canonicalize(&rest[..end]).ok())
        })
}
/// Names a kitchen binary runs under: installed, or as downloaded from a release (release.yml).
const PROGRAM_NAMES: &[&str] = &[
    "kitchen",
    "kitchen-darwin-arm64",
    "kitchen-darwin-x86_64",
    "kitchen-linux-x86_64",
    "kitchen-linux-aarch64",
];
fn is_supervisor_command(argv: &[String]) -> bool {
    matches!(argv, [program, command] if command == "supervisor"
        && Path::new(program).file_name().is_some_and(|name| PROGRAM_NAMES.iter().any(|n| name == *n)))
}
#[cfg(target_os = "linux")]
const ENV_SEPARATOR: char = '\0';
#[cfg(not(target_os = "linux"))]
const ENV_SEPARATOR: char = ' ';
/// Every visible process as its pid, argv and environment text.
#[cfg(target_os = "linux")]
fn processes() -> Vec<(u32, Vec<String>, String)> {
    let split = |bytes: Vec<u8>| -> Vec<String> {
        bytes
            .split(|b| *b == 0)
            .filter(|part| !part.is_empty())
            .map(|part| String::from_utf8_lossy(part).into_owned())
            .collect()
    };
    let Ok(entries) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let pid = entry.file_name().to_str()?.parse().ok()?;
            let argv = split(fs::read(entry.path().join("cmdline")).ok()?);
            let env = String::from_utf8_lossy(&fs::read(entry.path().join("environ")).ok()?)
                .trim_end_matches('\0')
                .to_owned();
            Some((pid, argv, env))
        })
        .collect()
}
/// Every visible process as its pid, argv and environment text. ps joins argv with spaces, so
/// only a command ending in ` supervisor` is split back out; its program path may hold spaces.
#[cfg(not(target_os = "linux"))]
fn processes() -> Vec<(u32, Vec<String>, String)> {
    let ps = |args: &[&str]| {
        Command::new("ps")
            .args(args)
            .output()
            .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
            .unwrap_or_default()
    };
    ps(&["-axww", "-o", "pid=,args="])
        .lines()
        .filter_map(|line| {
            let (pid, args) = line.trim_start().split_once(' ')?;
            let pid: u32 = pid.parse().ok()?;
            let program = args.trim_end().strip_suffix(" supervisor")?;
            // With -E, ps appends the environment to the same args, separated by spaces.
            let full = ps(&["-E", "-ww", "-o", "args=", "-p", &pid.to_string()]);
            let env = full.trim_end().strip_prefix(args.trim_end())?.trim_start();
            Some((
                pid,
                vec![program.to_owned(), "supervisor".to_owned()],
                env.to_owned(),
            ))
        })
        .collect()
}
impl Drop for Endpoint {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
        // A concurrently spawning child can hold an inherited descriptor until exec.
        unlock(&self._lock);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outside_macos_a_page_opens_only_in_a_named_browser() {
        let url = "file:///tmp/a.html";
        let none = |_: &str| false;
        assert_eq!(
            browser_command(Some("firefox --new-tab"), url, none).unwrap(),
            ["firefox", "--new-tab", url]
        );
        assert_eq!(
            browser_command(Some(":chromium %s --incognito:firefox"), url, none).unwrap(),
            ["chromium", url, "--incognito"]
        );
        let found = |name: &str| name == "sensible-browser";
        assert_eq!(
            browser_command(None, url, found).unwrap(),
            ["sensible-browser", url]
        );
        assert_eq!(
            browser_command(Some(""), url, |n: &str| n == "x-www-browser").unwrap(),
            ["x-www-browser", url]
        );
        assert_eq!(browser_command(None, url, none), None, "no generic opener");
    }

    #[test]
    fn only_web_addresses_and_local_html_files_open_as_explainers() {
        assert_eq!(
            page_url("https://example.com/a?b#c").unwrap(),
            "https://example.com/a?b#c"
        );
        assert_eq!(
            page_url("http://example.com").unwrap(),
            "http://example.com"
        );
        let dir = tempfile::tempdir().unwrap();
        let page = dir.path().join("my page.HTML");
        fs::write(&page, "<p>hi</p>").unwrap();
        let url = page_url(&page.to_string_lossy()).unwrap();
        let real = fs::canonicalize(&page).unwrap();
        assert_eq!(
            url,
            format!("file://{}", real.to_string_lossy().replace(' ', "%20"))
        );
        let text = dir.path().join("notes.txt");
        fs::write(&text, "x").unwrap();
        let app = dir.path().join("Thing.app.html");
        fs::create_dir(&app).unwrap();
        // A link resolves before it is judged: an .html name for a text file is refused, and
        // another name for an HTML file opens that file.
        let disguised = dir.path().join("looks.html");
        std::os::unix::fs::symlink(&text, &disguised).unwrap();
        let alias = dir.path().join("alias");
        std::os::unix::fs::symlink(&page, &alias).unwrap();
        assert_eq!(page_url(&alias.to_string_lossy()).unwrap(), url);
        for refused in [
            "https://",
            "http:///path",
            "https://example.com/a b",
            "https://example.com/\nrm",
            "javascript:alert(1)",
            "file:///etc/passwd",
            "-a Terminal",
            "page.html",
            &text.to_string_lossy(),
            &dir.path().join("gone.html").to_string_lossy(),
            &app.to_string_lossy(),
            &disguised.to_string_lossy(),
        ] {
            assert!(page_url(refused).is_err(), "{refused} opened");
        }
    }
    #[test]
    fn instance_values_are_whole_canonical_folders() {
        let root = tempfile::tempdir().unwrap();
        let short = root.path().join("foo");
        let spaced = root.path().join("foo bar");
        fs::create_dir(&short).unwrap();
        fs::create_dir(&spaced).unwrap();
        let canonical = |p: &Path| fs::canonicalize(p).unwrap();
        let sep = ENV_SEPARATOR;
        let env = format!("A=1{sep}KITCHEN_INSTANCE={}{sep}B=2", spaced.display());
        assert_eq!(instances(&env).collect::<Vec<_>>(), [canonical(&spaced)]);
        let env = format!("KITCHEN_INSTANCE={}", short.display());
        assert_eq!(instances(&env).collect::<Vec<_>>(), [canonical(&short)]);
        assert_eq!(instances("XKITCHEN_INSTANCE=/").count(), 0);
    }
    #[test]
    fn only_a_kitchen_supervisor_command_counts() {
        let argv = |words: &[&str]| words.iter().map(|w| w.to_string()).collect::<Vec<_>>();
        assert!(is_supervisor_command(&argv(&[
            "/opt/my tools/kitchen",
            "supervisor"
        ])));
        assert!(is_supervisor_command(&argv(&["kitchen", "supervisor"])));
        for asset in [
            "kitchen-darwin-arm64",
            "kitchen-darwin-x86_64",
            "kitchen-linux-x86_64",
            "kitchen-linux-aarch64",
        ] {
            let program = format!("/Users/me/Downloads/{asset}");
            assert!(
                is_supervisor_command(&argv(&[&program, "supervisor"])),
                "{asset}"
            );
        }
        for other in [
            &["python3", "decoy.py", "supervisor"][..],
            &["/usr/bin/python3", "supervisor"],
            &["kitchen", "hook"],
            &["kitchen-old", "supervisor"],
            &["kitchen-linux-arm64", "supervisor"],
            &["kitchen-darwin-arm64", "hook"],
        ] {
            assert!(!is_supervisor_command(&argv(other)), "{other:?}");
        }
    }
    #[test]
    fn the_kitchen_lock_outlasts_the_kitchen_folder_and_excludes_a_second_holder() {
        let root = tempfile::tempdir_in(
            std::env::var_os("KITCHEN_HOME").unwrap_or_else(|| std::env::temp_dir().into()),
        )
        .unwrap();
        let home = root.path().join("kitchens/k1");
        fs::create_dir_all(&home).unwrap();
        let held = lock_kitchen(&home, Duration::ZERO).unwrap();
        let error = lock_kitchen(&home, Duration::from_millis(100))
            .err()
            .unwrap();
        assert!(error.to_string().contains("is busy"), "{error}");
        fs::remove_dir_all(&home).unwrap();
        assert!(root.path().join("locks/k1.lock").exists());
        assert!(lock_kitchen(&home, Duration::ZERO).is_err());
        drop(held);
        let again = lock_kitchen(&home, Duration::ZERO).unwrap();
        drop(again);
    }
    #[test]
    fn endpoint_lock_and_stale_cleanup() {
        let root = tempfile::tempdir_in(
            std::env::var_os("KITCHEN_HOME").unwrap_or_else(|| std::env::temp_dir().into()),
        )
        .unwrap();
        // The lifecycle lock lives in <root>/locks, so the kitchen sits at <root>/kitchens/<id>.
        let home = tempfile::TempDir::new_in({
            let kitchens = root.path().join("kitchens");
            fs::create_dir_all(&kitchens).unwrap();
            kitchens
        })
        .unwrap();
        let lock = || lock_kitchen(home.path(), Duration::ZERO).unwrap();
        let first = Endpoint::bind(home.path(), lock()).unwrap();
        // A second supervisor is refused at the lifecycle lock, before it touches the folder.
        assert!(lock_kitchen(home.path(), Duration::ZERO).is_err());
        assert!(
            UnixStream::connect(crate::runtime::socket_path(home.path(), "control.sock").unwrap())
                .is_ok()
        );
        let inherited = first._lock.try_clone().unwrap();
        drop(first);
        assert!(
            !crate::runtime::socket_path(home.path(), "control.sock")
                .unwrap()
                .exists()
        );
        let stale =
            UnixListener::bind(crate::runtime::socket_path(home.path(), "control.sock").unwrap())
                .unwrap();
        drop(stale);
        let restarted = Endpoint::bind(home.path(), lock()).unwrap();
        drop(inherited);
        drop(restarted);
        assert!(
            !crate::runtime::socket_path(home.path(), "control.sock")
                .unwrap()
                .exists()
        );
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
    fn pids_that_name_a_group_or_every_process_are_never_signalled() {
        // kill(0, _) targets our own group and kill(-1, _) every process we may signal, so both
        // would report alive here if they reached kill.
        for pid in [0, 1 << 31, u32::MAX] {
            assert!(!alive(pid), "{pid}");
            assert_eq!(signal_target(pid), None, "{pid}");
        }
        assert_eq!(signal_target(1), Some(1));
        assert_eq!(signal_target(i32::MAX as u32), Some(i32::MAX));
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
fn process_info(pid: u32) -> Option<libc::proc_bsdinfo> {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
    // SAFETY: `info` provides exactly `size` writable bytes, and the kernel writes at most `size`.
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
    // SAFETY: the kernel reported writing all `size` bytes, and every bit pattern is valid for
    // proc_bsdinfo's integer and byte-array fields.
    Some(unsafe { info.assume_init() })
}
#[cfg(target_os = "macos")]
fn process_start(pid: u32) -> Option<u64> {
    let info = process_info(pid)?;
    (info.pbi_status != libc::SZOMB)
        .then_some(info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec)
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
        // SAFETY: the handler is an `extern "C" fn(c_int)` that only stores to an atomic, which
        // is async-signal-safe.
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

/// The terminal a full-screen command reads keys from, as its terminal library picks it:
/// standard input when that is a terminal, else `/dev/tty`.
pub struct KeyInput {
    /// `/dev/tty` when standard input is not a terminal.
    tty: Option<File>,
}
impl KeyInput {
    pub fn open() -> Result<KeyInput> {
        // SAFETY: isatty takes a plain descriptor and touches no memory.
        let tty = if unsafe { libc::isatty(libc::STDIN_FILENO) } == 1 {
            None
        } else {
            Some(
                OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open("/dev/tty")
                    .context("no terminal to read keys from")?,
            )
        };
        Ok(KeyInput { tty })
    }

    fn fd(&self) -> libc::c_int {
        self.tty
            .as_ref()
            .map_or(libc::STDIN_FILENO, |tty| tty.as_raw_fd())
    }

    /// Throws away whatever was typed and not yet read, a half-typed line included.
    pub fn discard_typed(&self) {
        // SAFETY: tcflush takes a plain descriptor and touches no memory; a failure only means
        // there was no terminal to flush.
        unsafe {
            libc::tcflush(self.fd(), libc::TCIFLUSH);
        }
    }

    /// Whether the terminal has hung up or closed. It never waits, and never reads.
    pub fn hung_up(&self) -> bool {
        let fd = self.fd();
        let mut poll = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: poll reads and writes the one pollfd it is given.
        let ready = unsafe { libc::poll(&mut poll, 1, 0) };
        ready > 0 && poll.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0
    }
}

pub fn parent_pid() -> u32 {
    // SAFETY: getppid takes no arguments, touches no memory we own, and cannot fail.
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
    // SAFETY: the pointer and length describe `bytes`, which outlives the call; the kernel writes
    // at most that many bytes.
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
    Some(process_info(pid)?.pbi_ppid)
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
    crate::runtime::validate(path)?;
    let stream = UnixStream::connect(path)
        .context("Codex control socket unavailable; check codex app-server daemon start")?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let (socket, _) =
        tungstenite::client("ws://localhost/", stream).map_err(|error| match error {
            tungstenite::HandshakeError::Failure(error) => anyhow::Error::new(error),
            error => anyhow::Error::new(error),
        })?;
    Ok(socket)
}
