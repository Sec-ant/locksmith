//! Public CLI registry workflows exercised against a local metadata server.
mod metadata_transport;
mod publication_recovery;
mod release_selection;

use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    path::Path,
    process::{Command, Output},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};
use tempfile::tempdir;

const CLI: &str = env!("CARGO_BIN_EXE_locksmith");
const INTEGRITY: &str = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";

struct Response {
    accept: Option<String>,
    path: String,
    auth: Option<String>,
}

struct Registry {
    base: String,
    stop: Arc<AtomicBool>,
    thread: thread::JoinHandle<Vec<Response>>,
}

impl Registry {
    fn serve(packages: BTreeMap<&'static str, Value>) -> Self {
        Self::serve_with_throttle(packages, |_| false)
    }

    fn serve_with_throttle(
        mut packages: BTreeMap<&'static str, Value>,
        mut throttle: impl FnMut(&str) -> bool + Send + 'static,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let base = format!("http://{address}");
        for (name, doc) in &mut packages {
            for (version, body) in doc["versions"].as_object_mut().unwrap() {
                body["name"] = (*name).into();
                if body.get("version").is_none() {
                    body["version"] = version.clone().into();
                }
                body["dist"] = json!({"integrity":INTEGRITY, "tarball":format!("{base}/artifacts/{name}-{version}.tgz")});
            }
        }
        let stop = Arc::new(AtomicBool::new(false));
        let done = Arc::clone(&stop);
        let thread = thread::spawn(move || {
            let mut requests = Vec::new();
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                if done.load(Ordering::Acquire) {
                    break;
                }
                let mut lines = BufReader::new(&stream).lines().map(Result::unwrap);
                let request = lines.next().unwrap();
                let path = request.split_whitespace().nth(1).unwrap();
                let headers: BTreeMap<_, _> = lines
                    .take_while(|line| !line.is_empty())
                    .map(|line| {
                        let (key, value) = line.split_once(':').unwrap();
                        (key.to_ascii_lowercase(), value.trim().to_owned())
                    })
                    .collect();
                let (registry, package) = path.rsplit_once('/').unwrap();
                let name = percent_encoding::percent_decode_str(package)
                    .decode_utf8()
                    .unwrap();
                requests.push(Response {
                    path: format!("{registry}/{name}"),
                    auth: headers.get("authorization").cloned(),
                    accept: headers.get("accept").cloned(),
                });
                let (status, body) = if throttle(&name) {
                    ("429 Too Many Requests", "{}".to_owned())
                } else {
                    packages
                        .get(name.as_ref())
                        .map_or(("404 Not Found", "{}".to_owned()), |doc| {
                            ("200 OK", doc.to_string())
                        })
                };
                write!(stream,"HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
            }
            requests
        });
        Self { base, stop, thread }
    }
    fn finish(self) -> Vec<Response> {
        self.stop.store(true, Ordering::Release);
        let _wake = std::net::TcpStream::connect(self.base.trim_start_matches("http://")).unwrap();
        self.thread.join().unwrap()
    }
}

fn run(dir: &Path, program: &str, args: &[&str]) -> Output {
    command(dir, program).args(args).output().unwrap()
}

fn command(dir: &Path, program: &str) -> Command {
    let mut command = Command::new(program);
    command
        .current_dir(dir)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", dir.join("home"))
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("NO_PROXY", "127.0.0.1");
    if program == CLI
        && let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE")
    {
        command.env("LLVM_PROFILE_FILE", profile);
    }
    command
}
fn write(dir: &Path, name: &str, doc: &Value) {
    fs::write(dir.join(name), doc.to_string()).unwrap();
}
fn output(result: Output) -> Value {
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    serde_saphyr::from_slice(&result.stdout).unwrap()
}
