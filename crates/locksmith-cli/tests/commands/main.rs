//! End-to-end command tests with isolated workspaces and real Git repositories.
mod converge_install;
mod driver_hook_evidence;
mod git_tree_reads;
mod hook_runtime;
mod inspection_inputs;
mod merge_driver;
mod output_modes;
mod repair_hook_evidence;
mod revision_repair;
mod runner_migration;
mod validate_workspace;
mod workspace_compatibility;
mod workspace_discovery;
mod workspace_settings;

use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

use locksmith::Lockfile;
use serde_json::{Value, json};
use tempfile::TempDir;

const CLI: &str = env!("CARGO_BIN_EXE_locksmith");

struct Repo(TempDir);
impl Repo {
    fn new() -> Self {
        let repo = Self(tempfile::tempdir().unwrap());
        repo.git(&["init", "-b", "main"]);
        repo.git(&["config", "user.name", "Test"]);
        repo.git(&["config", "user.email", "test@example.org"]);
        repo.git(&["config", "commit.gpgsign", "false"]);
        repo.git(&["config", "rerere.enabled", "false"]);
        repo.git(&[
            "config",
            "merge.locksmith.driver",
            &format!("'{}' driver run -- %O %A %B %P", CLI.replace('\'', "'\\''")),
        ]);
        repo.write(".gitattributes", "/pnpm-lock.yaml merge=locksmith\n");
        repo.write(
            "pnpm-workspace.yaml",
            "packages:\n  - 'apps/*'\n  - '!apps/ignored'\npmOnFail: ignore\n",
        );
        repo.write(
            "package.json",
            "{\"private\":true,\"packageManager\":\"pnpm@10.34.9\"}",
        );
        repo.side("base");
        repo.commit("base");
        repo.git(&["branch", "topic"]);
        repo
    }

    fn cmd(&self, exe: &str, args: &[&str]) -> Output {
        Command::new(exe)
            .current_dir(self.0.path())
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap()
    }
    fn git(&self, args: &[&str]) -> String {
        let out = self.cmd("git", args);
        assert!(out.status.success(), "{args:?}: {}", report(&out));
        String::from_utf8(out.stdout).unwrap()
    }
    fn write(&self, path: &str, value: &str) {
        write_input(self.0.path(), path, value);
    }
    #[cfg(unix)]
    fn stage_blob(&self, mode: &str, path: &[u8], data: &[u8]) {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
        fs::write(self.0.path().join("content"), data).unwrap();
        let id = self.git(&["hash-object", "-w", "content"]);
        let result = Command::new("git")
            .current_dir(self.0.path())
            .args(["update-index", "--add", "--cacheinfo", mode, id.trim()])
            .arg(OsStr::from_bytes(path))
            .output()
            .unwrap();
        assert!(result.status.success(), "{}", report(&result));
    }
    fn commit(&self, name: &str) {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-m", name]);
    }
    fn side(&self, side: &str) {
        let (left, right) = (
            if side == "ours" { "2.0.0" } else { "1.0.0" },
            if side == "theirs" { "3.0.0" } else { "1.0.0" },
        );
        // Distinct hunks: Git can combine both manifest edits before writing them to disk.
        self.write(
            "apps/web/package.json",
            &format!(
                r#"{{
  "name": "web",
  "dependencies": {{
    "left": "{left}"
  }},
  "devDependencies": {{
    "right": "^{right}"
  }}
}}
"#
            ),
        );
        let lock = json!({"lockfileVersion":"9.0", "settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
            "importers":{".":{},"apps/web":{"dependencies":{"left":{"specifier":left,"version":left}},"devDependencies":{"right":{"specifier":format!("^{right}"),"version":right}}}},
            "packages":{format!("left@{left}"):{"resolution":{"integrity":"sha512-left"}},format!("right@{right}"):{"resolution":{"integrity":"sha512-right"}}},
            "snapshots":{format!("left@{left}"): {},format!("right@{right}"): {}}});
        self.write("pnpm-lock.yaml", &lock.to_string());
    }
    fn branches(&self, extra: impl Fn(&Self, &str)) {
        for (branch, side) in [("main", "ours"), ("topic", "theirs")] {
            self.git(&["checkout", branch]);
            self.side(side);
            extra(self, side);
            self.commit(side);
        }
        self.git(&["checkout", "main"]);
    }
}

fn report(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn output_with_timeout(command: &mut Command) -> Output {
    use std::{
        io::Read,
        process::Stdio,
        sync::mpsc,
        thread,
        time::{Duration, Instant},
    };

    let mut process = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = process.stdout.take().unwrap();
    let mut stderr = process.stderr.take().unwrap();
    let out_reader = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        buf
    });
    let err_reader = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stderr.read_to_end(&mut buf);
        buf
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    let (_tx, rx) = mpsc::channel::<()>();
    let status = loop {
        if let Some(status) = process.try_wait().unwrap() {
            break status;
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            let _ = process.kill();
            let _ = process.wait();
            let _ = out_reader.join();
            let _ = err_reader.join();
            panic!("command did not finish: {command:?}");
        };
        let _ = rx.recv_timeout(remaining.min(Duration::from_millis(20)));
    };
    Output {
        status,
        stdout: out_reader.join().unwrap(),
        stderr: err_reader.join().unwrap(),
    }
}

fn graph(data: &[u8]) -> Value {
    let lock = Lockfile::parse(std::str::from_utf8(data).unwrap()).unwrap();
    lock.validate(locksmith::ValidateOptions::default())
        .unwrap();
    lock.project().unwrap().clone()
}

fn assert_both(graph: Value) {
    let deps = &graph["importers"]["apps/web"]["dependencies"];
    assert_eq!(deps["left"]["version"], "2.0.0");
    assert_eq!(
        graph["importers"]["apps/web"]["devDependencies"]["right"]["version"],
        "3.0.0"
    );
}

fn pin_right(repo: &Repo, version: &str) {
    let mut lock = graph(&fs::read(repo.0.path().join("pnpm-lock.yaml")).unwrap());
    let pin = &mut lock["importers"]["apps/web"]["devDependencies"]["right"]["version"];
    let previous = format!("right@{}", pin.as_str().unwrap());
    *pin = json!(version);
    for section in ["packages", "snapshots"] {
        let records = lock[section].as_object_mut().unwrap();
        let record = records.remove(&previous).unwrap();
        records.insert(format!("right@{version}"), record);
    }
    repo.write("pnpm-lock.yaml", &lock.to_string());
}

fn with_recorded_manager(version: &str, project: &str) -> String {
    let environment = json!({
        "lockfileVersion": "9.0",
        "importers": {".": {"packageManagerDependencies": {"pnpm": {"specifier": version, "version": version}}}},
        "packages": {format!("pnpm@{version}"): {"resolution": {}}},
        "snapshots": {format!("pnpm@{version}"): {}}
    });
    format!("---\n{environment}\n---\n{project}")
}

fn write_input(root: &Path, name: &str, contents: impl std::fmt::Display) {
    let path = root.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents.to_string()).unwrap();
}

fn age_file_before_staging(path: &Path) {
    // Stage an older mtime rather than leaving the file and index with
    // potentially indistinguishable timestamps on coarse filesystems.
    fs::OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000))
        .unwrap();
}

#[track_caller]
fn check_workspace(root: &Path, expected: i32, case: impl std::fmt::Debug) -> Output {
    let result = Command::new(CLI)
        .current_dir(root)
        .args(["validate", "--workspace"])
        .output()
        .unwrap();
    assert_eq!(
        result.status.code(),
        Some(expected),
        "{case:?}: {}",
        report(&result)
    );
    result
}

fn registry_command(root: &Path) -> Command {
    let mut command = Command::new(CLI);
    command
        .current_dir(root)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", root.join("home"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("GIT_CONFIG_NOSYSTEM", "1");
    if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
        command.env("LLVM_PROFILE_FILE", profile);
    }
    command
}

fn sha256_hook(source: &str) -> String {
    use base64::Engine;
    use sha2::{Digest, Sha256};
    format!(
        "sha256-{}",
        base64::engine::general_purpose::STANDARD.encode(Sha256::digest(source))
    )
}

fn record_hook_checksum(repo: &Repo, checksum: &str) {
    let mut lock = graph(&fs::read(repo.0.path().join("pnpm-lock.yaml")).unwrap());
    lock["pnpmfileChecksum"] = json!(checksum);
    repo.write("pnpm-lock.yaml", &lock.to_string());
}
