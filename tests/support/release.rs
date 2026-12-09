// A local release server, a signing key made for each test, and a writer for
// the programs tests run. Nothing here reaches the real releases.
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

pub type Files = Arc<Mutex<HashMap<String, Vec<u8>>>>;

/// Serves `files` by path over HTTP; counts the requests it saw. Like GitHub,
/// `latest/download/<file>` redirects to `download/<tag>/<file>` of the tag
/// stored under `latest`.
pub fn serve(files: Files, requests: Arc<Mutex<usize>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for socket in listener.incoming() {
            let Ok(mut socket) = socket else { continue };
            let mut reader = BufReader::new(socket.try_clone().unwrap());
            let mut first = String::new();
            if reader.read_line(&mut first).is_err() {
                continue;
            }
            loop {
                let mut line = String::new();
                match reader.read_line(&mut line) {
                    Ok(_) if line != "\r\n" && !line.is_empty() => {}
                    _ => break,
                }
            }
            *requests.lock().unwrap() += 1;
            let path = first.split(' ').nth(1).unwrap_or("/");
            let files = files.lock().unwrap();
            let latest = path.strip_prefix("/latest/download/").and_then(|file| {
                let tag = String::from_utf8(files.get("latest")?.clone()).ok()?;
                Some(format!("/download/{tag}/{file}"))
            });
            let (status, body) = match files.get(path.trim_start_matches('/')) {
                _ if latest.is_some() => ("302 Found", Vec::new()),
                Some(body) => ("200 OK", body.clone()),
                None => ("404 Not Found", Vec::new()),
            };
            drop(files);
            let location = latest.map(|l| format!("Location: {l}\r\n"));
            let head = format!(
                "HTTP/1.1 {status}\r\n{}Content-Length: {}\r\nConnection: close\r\n\r\n",
                location.unwrap_or_default(),
                body.len()
            );
            let _ = socket.write_all(head.as_bytes());
            let _ = socket.write_all(&body);
        }
    });
    url
}

pub struct Key(minisign::KeyPair);

impl Key {
    pub fn new() -> Key {
        Key(minisign::KeyPair::generate_unencrypted_keypair().unwrap())
    }

    pub fn public(&self) -> String {
        self.0.pk.to_base64()
    }

    pub fn sign(&self, bytes: &[u8], comment: &str) -> Vec<u8> {
        minisign::sign(Some(&self.0.pk), &self.0.sk, bytes, Some(comment), None)
            .unwrap()
            .to_string()
            .into_bytes()
    }
}

/// The release asset name for the platform the tests run on.
pub fn asset() -> String {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        os => os,
    };
    let arch = match (os, std::env::consts::ARCH) {
        ("darwin", "aarch64") => "arm64",
        (_, arch) => arch,
    };
    format!("kitchen-{os}-{arch}")
}

/// A release server holding signed releases.
pub struct Releases {
    pub files: Files,
    pub requests: Arc<Mutex<usize>>,
    pub url: String,
    pub key: Key,
}

impl Releases {
    pub fn new() -> Releases {
        let (files, requests) = (Files::default(), Arc::default());
        let url = serve(files.clone(), Arc::clone(&requests));
        Releases {
            files,
            requests,
            url,
            key: Key::new(),
        }
    }

    pub fn put(&self, path: &str, bytes: Vec<u8>) {
        self.files.lock().unwrap().insert(path.into(), bytes);
    }

    pub fn get(&self, path: &str) -> Vec<u8> {
        self.files.lock().unwrap()[path].clone()
    }

    /// `path` and its signature by `key`, with the trusted comment `kitchen <tag>`.
    pub fn put_signed(&self, path: &str, bytes: &[u8], key: &Key, tag: &str) {
        self.put(path, bytes.to_vec());
        self.put(
            &format!("{path}.minisig"),
            key.sign(bytes, &format!("kitchen {tag}")),
        );
    }

    /// Publishes `binary` as build `build`, with its signed `latest.json`, and
    /// makes it the latest release; returns its tag.
    pub fn release(&self, build: u64, binary: &[u8]) -> String {
        use sha2::Digest;
        let tag = format!("v{}-{build}", env!("CARGO_PKG_VERSION"));
        let folder = format!("download/{tag}");
        let hash = format!("{:x}", sha2::Sha256::digest(binary));
        let sums = format!("{hash}  {}\n{hash}  kitchen-other-platform\n", asset());
        self.put_signed(
            &format!("{folder}/SHA256SUMS"),
            sums.as_bytes(),
            &self.key,
            &tag,
        );
        self.put(&format!("{folder}/{}", asset()), binary.to_vec());
        let latest = format!(r#"{{"tag":"{tag}","build":{build}}}"#);
        self.put_signed(
            &format!("{folder}/latest.json"),
            latest.as_bytes(),
            &self.key,
            &tag,
        );
        self.put("latest", tag.clone().into_bytes());
        tag
    }
}

/// Writes a program for a test to run, through a child process. A file this process held open for
/// writing could not be run: any child another test thread forks meanwhile inherits that open
/// file until it execs, and Linux refuses to exec a file open for writing (ETXTBSY).
pub fn write_executable(path: &std::path::Path, contents: &[u8], mode: &str) {
    let mut child = std::process::Command::new("sh")
        .args(["-c", r#"cat > "$1" && chmod "$2" "$1""#, "sh"])
        .arg(path)
        .arg(mode)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(contents).unwrap();
    assert!(child.wait().unwrap().success(), "cannot write {path:?}");
}
