//! Use Node's own type eraser for TypeScript helpers. Only the fixed program
//! below runs in Node. The resulting module executes in the workspace's QuickJS context.
use std::{
    io::{Read, Seek, Write},
    process::{Command, Stdio},
    sync::OnceLock,
    time::{Duration, Instant},
};

use crate::status::Result;
use serde::Deserialize;

static RUNTIME: OnceLock<(String, String)> = OnceLock::new();

const PROBE: &str = r"
const input = require('node:fs').readFileSync(0, 'utf8');
const source = input && require('node:module').stripTypeScriptTypes(input);
process.stdout.write(JSON.stringify([process.arch, process.versions.node, source]));
";

#[derive(Deserialize)]
struct Output(String, String, String);

fn run(source: &str, deadline: Instant) -> Result<String> {
    let mut input = tempfile::tempfile()?;
    input.write_all(source.as_bytes())?;
    input.rewind()?;
    let mut output = tempfile::tempfile()?;
    let mut diagnostic = tempfile::tempfile()?;
    let mut child = Command::new("node")
        .args(["--no-warnings", "--input-type=commonjs", "-e", PROBE])
        .env_clear()
        .envs(
            ["PATH", "SystemRoot"]
                .into_iter()
                .filter_map(|key| std::env::var_os(key).map(|value| (key, value))),
        )
        .stdin(Stdio::from(input))
        .stdout(output.try_clone()?)
        .stderr(diagnostic.try_clone()?)
        .spawn()
        .map_err(|e| format!("pnpmfile needs Node.js on PATH: {e}"))?;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            child.wait()?;
            return Err("pnpmfile exceeded its execution deadline".into());
        }
        std::thread::sleep(Duration::from_millis(2));
    };
    if !status.success() {
        diagnostic.rewind()?;
        let mut reason = String::new();
        diagnostic.take(8192).read_to_string(&mut reason)?;
        return Err(format!("Node could not strip TypeScript types: {reason}").into());
    }
    output.rewind()?;
    let Output(arch, version, source) = serde_json::from_reader(output)?;
    RUNTIME.get_or_init(|| (arch, version));
    Ok(source)
}

pub(super) fn strip(path: &str, source: &str, deadline: Instant) -> Result<String> {
    if std::path::Path::new(path)
        .iter()
        .any(|p| p == "node_modules")
    {
        return Err(format!(
            "stripping TypeScript in node_modules requires the native loader: {path}"
        )
        .into());
    }
    run(source, deadline).map_err(|e| format!("{path}: {e}").into())
}

pub(super) fn runtime(deadline: Instant) -> Result<(String, String)> {
    if RUNTIME.get().is_none() {
        run("", deadline)?;
    }
    Ok(RUNTIME.get().expect("queried Node runtime").clone())
}
