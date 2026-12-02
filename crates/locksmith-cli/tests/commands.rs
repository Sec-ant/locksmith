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
            &format!("'{}' driver run %O %A %B %P", CLI.replace('\'', "'\\''")),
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
#[test]
fn normal_merge_collects_the_cleanly_merged_manifest() {
    let r = Repo::new();
    r.branches(|_, _| {});
    let merge = r.cmd("git", &["merge", "--no-edit", "topic"]);
    assert!(merge.status.success(), "{}", report(&merge));
    assert_both(graph(r.git(&["show", "HEAD:pnpm-lock.yaml"]).as_bytes()));
}
#[test]
fn git_merge_reads_the_final_workspace_with_the_selected_bootstrap_version() {
    let repo = Repo::new();
    repo.write(
        "package.json",
        r#"{"devEngines":{"packageManager":{"name":"pnpm","version":"^12.18.0"}}}"#,
    );
    let write_project = |pnpm: &str, tool: &str, scoped: bool| {
        let settings = if scoped {
            "projectScopedOptionalPeers: true\n"
        } else {
            ""
        };
        repo.write(
            "pnpm-workspace.yaml",
            &format!("packages: []\nconfigDependencies: {{tool: '{tool}'}}\n{settings}"),
        );
        let bootstrap = json!({"lockfileVersion":"9.0","importers":{".":{
            "configDependencies":{"tool":{"specifier":tool,"version":tool}},
            "packageManagerDependencies":{"pnpm":{"specifier":"^12.18.0","version":pnpm}}}},
            "packages":{format!("pnpm@{pnpm}"):{"resolution":{}},format!("tool@{tool}"):{"resolution":{}}},
            "snapshots":{format!("pnpm@{pnpm}"): {},format!("tool@{tool}"): {}}});
        let mut project = json!({"lockfileVersion":"9.0","importers":{".":{}}});
        if scoped {
            project["settings"] = json!({"projectScopedOptionalPeers":true});
        }
        repo.write(
            "pnpm-lock.yaml",
            &format!("---\n{bootstrap}\n---\n{project}\n"),
        );
    };
    write_project("12.18.0", "1.0.0", false);
    repo.commit("configure the bootstrap range");
    repo.git(&["branch", "-f", "topic", "HEAD"]);
    write_project("12.18.1", "1.0.0", false);
    repo.commit("update pnpm on main");
    repo.git(&["switch", "topic"]);
    write_project("12.21.0", "2.0.0", true);
    repo.commit("update the configuration package and pnpm");
    repo.git(&["switch", "main"]);
    repo.git(&["merge", "--no-commit", "topic"]);
    let merged = Lockfile::parse(&repo.git(&["show", ":pnpm-lock.yaml"])).unwrap();
    assert_eq!(
        merged.recorded_pnpm_version().unwrap().to_string(),
        "12.21.0"
    );
    assert_eq!(
        merged.project().unwrap()["settings"]["projectScopedOptionalPeers"],
        true
    );
}

#[test]
fn git_merge_keeps_the_bootstrap_of_the_runner_that_loaded_the_workspace() {
    let repo = Repo::new();
    repo.write("package.json", "{}");
    repo.write("pnpm-workspace.yaml", "packages: []\n");
    let project = "lockfileVersion: '9.0'\nimporters: {.: {}}\n";
    repo.write("pnpm-lock.yaml", project);
    repo.commit("project without a bootstrap manager");
    repo.git(&["branch", "-f", "topic", "HEAD"]);
    repo.write("pnpm-lock.yaml", &format!("{project}# main\n"));
    repo.commit("change the project lock on main");
    repo.git(&["switch", "topic"]);
    repo.write("package.json", r#"{"pnpm":false}"#);
    let env = json!({"lockfileVersion":"9.0","importers":{".":{"packageManagerDependencies":{
        "pnpm":{"specifier":"^12","version":"12.21.0"}}}},
        "packages":{"pnpm@12.21.0":{"resolution":{}}},"snapshots":{"pnpm@12.21.0":{}}});
    repo.write("pnpm-lock.yaml", &format!("---\n{env}\n---\n{project}"));
    repo.commit("upgrade to a runner that ignores the legacy pnpm field");
    repo.git(&["switch", "main"]);
    repo.git(&["merge", "--no-commit", "topic"]);
    let lock = Lockfile::parse(&repo.git(&["show", ":pnpm-lock.yaml"])).unwrap();
    assert_eq!(
        lock.recorded_pnpm_version(),
        Some("12.21.0".parse().unwrap())
    );
}

#[test]
fn unrelated_source_and_excluded_manifest_conflicts_leave_lock_resolved() {
    let r = Repo::new();
    r.branches(|r, side| {
        r.write("index.ts", side);
        r.write("apps/ignored/package.json", side);
    });
    let merge = r.cmd("git", &["merge", "--no-edit", "topic"]);
    assert!(!merge.status.success());
    assert_eq!(
        r.git(&["diff", "--name-only", "--diff-filter=U"]),
        "apps/ignored/package.json\nindex.ts\n",
        "{}",
        report(&merge)
    );
    assert_both(graph(r.git(&["show", ":pnpm-lock.yaml"]).as_bytes()));
}

#[test]
fn only_active_hook_conflicts_block_the_lockfile_merge() {
    for ignored in [true, false] {
        let repo = Repo::new();
        repo.write(
            "pnpm-workspace.yaml",
            &format!(
                "packages: ['apps/*']\nignorePnpmfile: {ignored}\npnpmfile: hooks/custom.cjs\n"
            ),
        );
        repo.commit("configure the workspace hook");
        repo.git(&["branch", "-f", "topic", "HEAD"]);
        repo.branches(|repo, side| {
            for path in [".pnpmfile.cjs", "hooks/custom.cjs"] {
                repo.write(path, side);
            }
        });

        let out = repo.cmd("git", &["merge", "--no-edit", "topic"]);
        assert!(!out.status.success());
        let conflicts = repo.git(&["diff", "--name-only", "--diff-filter=U"]);
        if ignored {
            assert_eq!(
                conflicts,
                ".pnpmfile.cjs\nhooks/custom.cjs\n",
                "{}",
                report(&out)
            );
            assert_both(graph(repo.git(&["show", ":pnpm-lock.yaml"]).as_bytes()));
        } else {
            assert_eq!(
                conflicts,
                ".pnpmfile.cjs\nhooks/custom.cjs\npnpm-lock.yaml\n",
                "{}",
                report(&out)
            );
            assert!(report(&out).contains("resolve dependency configuration first"));
        }
    }
}

#[cfg(unix)]
#[test]
fn only_the_selected_default_hook_follows_conflicted_symlink_targets() {
    for (hook, active) in [(".pnpmfile.cjs", true), (".pnpmfile.mjs", false)] {
        let repo = Repo::new();
        repo.write("tools/hook", "module.exports = {};\n");
        std::os::unix::fs::symlink("tools/hook", repo.0.path().join(hook)).unwrap();
        repo.commit("store the hook through a symlink");
        repo.git(&["branch", "-f", "topic", "HEAD"]);
        repo.branches(|r, side| r.write("tools/hook", side));
        let out = repo.cmd("git", &["merge", "--no-edit", "topic"]);
        assert!(!out.status.success());
        let conflicts = repo.git(&["diff", "--name-only", "--diff-filter=U"]);
        assert!(conflicts.lines().any(|p| p == "tools/hook"));
        assert_eq!(
            conflicts.lines().any(|p| p == "pnpm-lock.yaml"),
            active,
            "{hook}: {}",
            report(&out)
        );
    }
}

#[test]
fn names_conflicted_configuration_and_preserves_all_lock_stages() {
    let r = Repo::new();
    r.branches(|r, side| {
        let path = r.0.path().join("apps/web/package.json");
        let contents = fs::read_to_string(path)
            .unwrap()
            .replace("\"web\"", &format!("\"{side}\""));
        r.write("apps/web/package.json", &contents);
        r.write(
            ".npmrc",
            &format!("strict-peer-dependencies={}\n", side == "ours"),
        );
    });
    let merge = r.cmd("git", &["merge", "--no-edit", "topic"]);
    let message = report(&merge);
    assert!(!merge.status.success());
    assert!(
        message
            .contains("resolve dependency configuration first:\n  .npmrc\n  apps/web/package.json"),
        "{message}"
    );
    assert_eq!(
        r.git(&["ls-files", "-u", "--", "pnpm-lock.yaml"])
            .lines()
            .count(),
        3
    );
    let text = fs::read_to_string(r.0.path().join("pnpm-lock.yaml")).unwrap();
    assert!(text.contains("<<<<<<< ours"));
    assert!(text.contains("======="));
    assert!(text.contains(">>>>>>> theirs"));
    assert!(text.contains("left@2.0.0") && text.contains("right@3.0.0"));
}
#[test]
fn ordinary_cli_merge_works_outside_git() {
    let temp = tempfile::tempdir().unwrap();
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../locksmith/tests/fixtures/pnpm10");
    let output = Command::new(CLI)
        .arg("merge")
        .args(["base.yaml", "ours.yaml", "theirs.yaml"].map(|p| fixtures.join(p)))
        .current_dir(temp.path())
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", report(&output));
    let graph = graph(&output.stdout);
    let deps = &graph["importers"]["."]["dependencies"];
    assert_eq!(deps["is-even"]["version"], "1.0.0");
    assert_eq!(deps["is-buffer"]["version"], "2.0.5");
}
#[test]
fn converge_reads_ref_and_worktree_and_outputs_only_required_changes() {
    let r = Repo::new();
    let path = r.0.path().join("pnpm-lock.yaml");
    let baseline = fs::read(&path).unwrap();
    let same = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(same.status.success(), "{}", report(&same));
    assert_eq!(same.stdout, baseline);
    let workspace = r.0.path().join("pnpm-workspace.yaml");
    let yaml = fs::read_to_string(&workspace).unwrap();
    fs::write(&workspace, format!("# workspace packages\n{yaml}")).unwrap();
    let equivalent = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(equivalent.status.success(), "{}", report(&equivalent));
    assert_eq!(equivalent.stdout, baseline);
    r.side("ours");
    let mut drifted = graph(&fs::read(&path).unwrap());
    drifted["importers"]["apps/web"]["devDependencies"]["right"]["version"] = json!("1.5.0");
    for section in ["packages", "snapshots"] {
        let old = drifted[section]
            .as_object_mut()
            .unwrap()
            .remove("right@1.0.0")
            .unwrap();
        drifted[section]["right@1.5.0"] = old;
    }
    r.write("pnpm-lock.yaml", &drifted.to_string());
    let candidate = fs::read(&path).unwrap();
    let out = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(out.status.success(), "{}", report(&out));
    assert_eq!(
        graph(&out.stdout)["importers"]["apps/web"]["dependencies"]["left"]["version"],
        "2.0.0"
    );
    assert_eq!(
        graph(&out.stdout)["importers"]["apps/web"]["devDependencies"]["right"]["version"],
        "1.0.0"
    );
    assert_eq!(fs::read(&path).unwrap(), candidate);
    r.write("pnpm-workspace.yaml", "packages: ['other/*']");
    let rejected = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(!rejected.status.success());
    assert!(report(&rejected).contains("pnpm-workspace.yaml"));
    assert!(rejected.stdout.is_empty());
}

#[test]
fn converge_in_a_nested_workspace_discovers_untracked_members() {
    for (pattern, member) in [("apps/*", "apps/web"), ("apps/**", "apps/team/web")] {
        let r = Repo::new();
        r.write("nested/package.json", "{}");
        r.write(
            "nested/pnpm-workspace.yaml",
            &format!("packages: ['{pattern}']"),
        );
        r.write("nested/.gitignore", "apps/ignored/\n");
        let mut lock = json!({"lockfileVersion":"9.0","importers":{".":{}}});
        r.write("nested/pnpm-lock.yaml", &lock.to_string());
        r.commit("nested workspace");

        r.write("nested/apps/ignored/package.json", "ignored by Git");
        r.write(
            &format!("nested/{member}/package.json"),
            r#"{"name":"new-member","dependencies":{"local":"link:../local"}}"#,
        );
        lock["importers"][member] = json!({"dependencies":{"local":{"specifier":"link:../local","version":"link:../local"}}});
        r.write("nested/pnpm-lock.yaml", &lock.to_string());

        let out = Command::new(CLI)
            .current_dir(r.0.path().join("nested"))
            .args(["converge", "HEAD"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", report(&out));
        assert_eq!(graph(&out.stdout)["importers"], lock["importers"]);
    }
}

#[test]
fn converge_across_a_pnpm_upgrade_keeps_baseline_pins_and_applies_final_overrides() {
    let r = Repo::new();
    let make = |child: &str, old: bool| {
        let mut lock = json!({"lockfileVersion":"9.0","settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
            "importers":{".":{"dependencies":{"plugin":{"specifier":"1.0.0","version":"1.0.0"}}}},
            "packages":{"plugin@1.0.0":{"resolution":{"integrity":"sha512-plugin"}},
                format!("child@{child}"):{"resolution":{"integrity":format!("sha512-{child}")}}},
            "snapshots":{"plugin@1.0.0":{"dependencies":{"child":child}},format!("child@{child}"):{}}});
        if old {
            lock["packages"]["plugin@1.0.0"]["peerDependencies"] = json!({"color":"*"});
            lock["packages"]["plugin@1.0.0"]["peerDependenciesMeta"] =
                json!({"color":{"optional":true}});
        } else {
            lock["overrides"] = json!({"plugin>color":"-"});
        }
        lock.to_string()
    };
    let manifest = |version: &str| {
        json!({"packageManager":format!("pnpm@{version}"),"dependencies":{"plugin":"1.0.0"}})
            .to_string()
    };
    r.git(&["rm", "apps/web/package.json"]);
    r.write(
        "pnpm-workspace.yaml",
        "packages: []\nonlyBuiltDependencies: []\n",
    );
    r.write("package.json", &manifest("10.33.2"));
    r.write("pnpm-lock.yaml", &make("1.0.0", true));
    r.commit("before upgrade");
    r.write(
        "pnpm-workspace.yaml",
        "packages: []\npmOnFail: ignore\nallowBuilds: {}\noverrides: {'plugin>color': '-'}\n",
    );
    r.write("package.json", &manifest("12.21.0"));
    r.write("pnpm-lock.yaml", &make("1.1.0", false));
    let out = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(out.status.success(), "{}", report(&out));
    let result = graph(&out.stdout);
    assert_eq!(
        result["snapshots"]["plugin@1.0.0"]["dependencies"]["child"],
        "1.0.0"
    );
    assert!(
        result["packages"]["plugin@1.0.0"]
            .get("peerDependencies")
            .is_none()
    );
    assert!(
        result["packages"]["plugin@1.0.0"]
            .get("peerDependenciesMeta")
            .is_none()
    );
    assert_eq!(result["overrides"]["plugin>color"], "-");
    r.write("pnpm-lock.yaml", std::str::from_utf8(&out.stdout).unwrap());
    let repeat = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(repeat.status.success(), "{}", report(&repeat));
    assert_eq!(repeat.stdout, out.stdout);
    r.write("pnpm-lock.yaml", &make("1.0.0", true));
    let stale = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(!stale.status.success());
    assert!(stale.stdout.is_empty());
    assert!(report(&stale).contains("overrides"));
}

#[test]
fn a_runner_upgrade_can_select_another_unchanged_default_hook() {
    let repo = Repo::new();
    repo.write(".pnpmfile.cjs", "module.exports = {};\n");
    repo.write(
        ".pnpmfile.mjs",
        "export const hooks = { readPackage(pkg) {return pkg} }\n",
    );
    let mut lock = graph(repo.git(&["show", "HEAD:pnpm-lock.yaml"]).as_bytes());
    // pnpm 10 uses the CJS file; pnpm 12 selects the ES module.
    lock["pnpmfileChecksum"] = json!("sha256-giK4Fp7obyXNzNhNNANABgrj8M/1Xi6p00TXwzJzO3E=");
    repo.write("pnpm-lock.yaml", &lock.to_string());
    repo.commit("track both default hooks");
    repo.write("package.json", r#"{"packageManager":"pnpm@12.21.0"}"#);
    lock["pnpmfileChecksum"] = json!("sha256-hcrgxuD4yzd6wArCpuECMwsXbpMreZHhRY4a0MX/XXA=");
    repo.write("pnpm-lock.yaml", &lock.to_string());
    let out = repo.cmd(CLI, &["converge", "HEAD"]);
    assert!(out.status.success(), "{}", report(&out));
    assert_eq!(
        graph(&out.stdout)["pnpmfileChecksum"],
        lock["pnpmfileChecksum"]
    );
    repo.write(".pnpmfile.mjs", "export const hooks = {};\n");
    let out = repo.cmd(CLI, &["converge", "HEAD"]);
    assert!(!out.status.success());
}

#[test]
fn a_newly_recorded_runner_uses_the_installed_patch_contents() {
    let r = Repo::new();
    let manager = |policy| {
        json!({"devEngines":{"packageManager":{"name":"pnpm","version":"12.21.0","onFail":policy}}})
            .to_string()
    };
    r.write("package.json", &manager("ignore"));
    r.write(
        "pnpm-workspace.yaml",
        "packages: []\nallowUnusedPatches: true\npatchedDependencies: {unused: unused.patch}\n",
    );
    r.write("unused.patch", "old\n");
    let project = json!({"lockfileVersion":"9.0","importers":{".":{}},"patchedDependencies":{"unused":"01d09d19c2139a46aebfb577780d123d7396e97201bc7ead210a2ebff8239dee"}});
    r.write("pnpm-lock.yaml", &project.to_string());
    r.commit("use a patch without managing pnpm");
    r.write("package.json", &manager("download"));
    let boot = json!({"lockfileVersion":"9.0","importers":{".":{"packageManagerDependencies":{"pnpm":{"specifier":"12.21.0","version":"12.21.0"}}}},"packages":{"pnpm@12.21.0":{"resolution":{}}},"snapshots":{"pnpm@12.21.0":{}}});
    r.write("pnpm-lock.yaml", &format!("---\n{boot}\n---\n{project}\n"));
    let out = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(out.status.success(), "{}", report(&out));
    assert_eq!(
        graph(&out.stdout)["patchedDependencies"],
        project["patchedDependencies"]
    );
}

#[test]
fn converge_accepts_changes_to_an_ignored_explicit_hook_across_pnpm_versions() {
    let repo = Repo::new();
    repo.write(
        "pnpm-workspace.yaml",
        "packages: ['apps/*']\npmOnFail: ignore\nignorePnpmfile: true\npnpmfile: hooks/custom.cjs\n",
    );
    repo.write("hooks/custom.cjs", "module.exports = {};\n");
    repo.commit("ignore the workspace hook");
    let original = graph(repo.git(&["show", "HEAD:pnpm-lock.yaml"]).as_bytes());
    repo.write("hooks/custom.cjs", "module.exports = { hooks: {} };\n");

    for version in ["10.34.9", "12.21.0"] {
        repo.write(
            "package.json",
            &json!({"private":true,"packageManager":format!("pnpm@{version}")}).to_string(),
        );
        let out = repo.cmd(CLI, &["converge", "HEAD"]);
        assert!(out.status.success(), "{version}: {}", report(&out));
        let result = graph(&out.stdout);
        assert_eq!(result["importers"], original["importers"]);
        assert_eq!(result["snapshots"], original["snapshots"]);
    }
}

#[test]
fn converge_accepts_a_removed_dot_relative_patch_during_a_pnpm_upgrade() {
    let r = Repo::new();
    let workspace = r.git(&["show", "HEAD:pnpm-workspace.yaml"]);
    let unpatched = r.git(&["show", "HEAD:pnpm-lock.yaml"]);
    let mut baseline = graph(unpatched.as_bytes());
    // SHA-256 of the baseline patch contents, "old\n".
    let hash = "01d09d19c2139a46aebfb577780d123d7396e97201bc7ead210a2ebff8239dee";
    let pin = format!("1.0.0(patch_hash={hash})");
    baseline["patchedDependencies"] = json!({"left":{"hash":hash,"path":"patches/left.patch"}});
    baseline["importers"]["apps/web"]["dependencies"]["left"]["version"] = json!(pin);
    let snapshots = baseline["snapshots"].as_object_mut().unwrap();
    let body = snapshots.remove("left@1.0.0").unwrap();
    snapshots.insert(format!("left@{pin}"), body);
    r.write("pnpm-lock.yaml", &baseline.to_string());
    r.write("patches/left.patch", "old\n");
    r.write(
        "pnpm-workspace.yaml",
        &format!("{workspace}\npatchedDependencies:\n  left: ./patches/left.patch\n"),
    );
    r.commit("patch left");

    r.git(&["rm", "patches/left.patch"]);
    r.write("pnpm-workspace.yaml", &workspace);
    r.write("pnpm-lock.yaml", &unpatched);
    r.write(
        "package.json",
        r#"{"private":true,"packageManager":"pnpm@12.21.0"}"#,
    );
    let out = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(out.status.success(), "{}", report(&out));
    let result = graph(&out.stdout);
    assert!(result.get("patchedDependencies").is_none());
    assert_eq!(
        result["importers"]["apps/web"]["dependencies"]["left"]["version"],
        "1.0.0"
    );
}

#[test]
fn a_widened_catalog_keeps_one_release_across_new_and_existing_consumers() {
    let r = Repo::new();
    for (install, range, version) in [(false, "1.0.0", "1.0.0"), (true, "^1", "1.1.0")] {
        r.write(
            "pnpm-workspace.yaml",
            &format!("packages: ['apps/*']\ncatalog:\n  right: '{range}'\n"),
        );
        let mut doc = json!({"lockfileVersion":"9.0","importers":{".":{}},
            "catalogs":{"default":{"right":{"specifier":range,"version":version}}},
            "packages":{format!("right@{version}"):{"resolution":{"integrity":"sha512-right"}}},
            "snapshots":{format!("right@{version}"):{}}});
        let group = if install {
            "devDependencies"
        } else {
            "dependencies"
        };
        let consumers = if install {
            &["web", "mobile"][..]
        } else {
            &["web"][..]
        };
        for id in consumers {
            r.write(
                &format!("apps/{id}/package.json"),
                &json!({"name":id,group:{"right":"catalog:"}}).to_string(),
            );
            doc["importers"][format!("apps/{id}")] =
                json!({group:{"right":{"specifier":"catalog:","version":version}}});
        }
        r.write("pnpm-lock.yaml", &doc.to_string());
        if !install {
            r.commit("catalog baseline");
        }
    }
    let out = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(out.status.success(), "{}", report(&out));
    let doc = graph(&out.stdout);
    assert_eq!(
        doc["catalogs"]["default"]["right"],
        json!({"specifier":"^1","version":"1.0.0"})
    );
    for id in ["apps/web", "apps/mobile"] {
        assert_eq!(
            doc["importers"][id],
            json!({"devDependencies":{"right":{"specifier":"catalog:","version":"1.0.0"}}})
        );
    }
    assert_eq!(doc["snapshots"], json!({"right@1.0.0":{}}));
    fs::write(r.0.path().join("pnpm-lock.yaml"), &out.stdout).unwrap();
    let repeated = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(repeated.status.success(), "{}", report(&repeated));
    assert_eq!(repeated.stdout, out.stdout);
}

#[test]
fn merged_intent_with_an_unavailable_release_leaves_lock_unmerged() {
    let r = Repo::new();
    r.branches(|r, side| {
        if side == "ours" {
            let path = r.0.path().join("apps/web/package.json");
            let manifest = fs::read_to_string(path).unwrap().replace("2.0.0", "11.3.2");
            r.write("apps/web/package.json", &manifest);
        }
    });
    let merge = r.cmd("git", &["merge", "--no-edit", "topic"]);
    assert!(!merge.status.success());
    assert_eq!(
        r.git(&["diff", "--name-only", "--diff-filter=U"]),
        "pnpm-lock.yaml\n"
    );
    assert!(report(&merge).contains("left"), "{}", report(&merge));
}

#[test]
fn conflicted_patch_is_named_even_when_the_manifests_merge_cleanly() {
    let r = Repo::new();
    r.branches(|r, side| {
        r.write("pnpm-workspace.yaml", "packages: ['apps/*', '!apps/ignored']\npatchedDependencies:\n  left: ./patches/left.patch\n");
        r.write("patches/left.patch", side);
    });
    let out = r.cmd("git", &["merge", "--no-edit", "topic"]);
    assert!(!out.status.success());
    assert!(
        report(&out).contains("resolve dependency configuration first:\n  patches/left.patch"),
        "{}",
        report(&out)
    );
    assert_eq!(
        r.git(&["ls-files", "-u", "--", "pnpm-lock.yaml"])
            .lines()
            .count(),
        3
    );
}

#[test]
fn explicit_cli_context_selects_pins_without_a_git_checkout() {
    let r = Repo::new();
    let dir = tempfile::tempdir().unwrap();
    for side in ["base", "ours", "theirs"] {
        r.side(side);
        fs::copy(r.0.path().join("pnpm-lock.yaml"), dir.path().join(side)).unwrap();
    }
    let context = json!({
        "target":"ours",
        "manifests": {".":{}, "apps/web":{"dependencies":{"left":"2.0.0"},"devDependencies":{"right":"^3.0.0"}}},
        "configuration":{}, "configurations":[{},{},{}], "patches":{}
    });
    fs::write(dir.path().join("context.json"), context.to_string()).unwrap();
    let out = Command::new(CLI)
        .current_dir(dir.path())
        .args([
            "merge",
            "base",
            "ours",
            "theirs",
            "--context",
            "context.json",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", report(&out));
    assert_both(graph(&out.stdout));
}

#[test]
fn explicit_cli_context_defaults_omitted_patches_to_an_empty_map() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_input(
        root,
        "lock.yaml",
        "lockfileVersion: '9.0'\nimporters: {'.': {}}\n",
    );
    let context = json!({
        "target": "ours", "manifests": {".": {}},
        "configurations": [{}, {}, {}], "configuration": {}
    });
    let merge = |context: &Value| {
        write_input(root, "context.json", context);
        Command::new(CLI)
            .current_dir(root)
            .args([
                "merge",
                "lock.yaml",
                "lock.yaml",
                "lock.yaml",
                "--context",
                "context.json",
            ])
            .output()
            .unwrap()
    };
    let implicit = merge(&context);
    assert!(implicit.status.success(), "{}", report(&implicit));

    let mut configured = context.clone();
    configured["configuration"]["patchedDependencies"] = json!({"pkg": "patches/pkg.patch"});
    let missing = merge(&configured);
    assert_eq!(missing.status.code(), Some(1), "{}", report(&missing));
    assert!(missing.stdout.is_empty());
    assert!(report(&missing).contains("missing patch contents: patches/pkg.patch"));

    let mut explicit = context;
    explicit["patches"] = json!({});
    let empty = merge(&explicit);
    assert!(empty.status.success(), "{}", report(&empty));
    assert_eq!(implicit.stdout, empty.stdout);
    Lockfile::parse(&String::from_utf8(implicit.stdout).unwrap())
        .unwrap()
        .validate(locksmith::ValidateOptions::default())
        .unwrap();

    for invalid in [Value::Null, json!({"patches/pkg.patch": 1})] {
        explicit["patches"] = invalid;
        let result = merge(&explicit);
        assert_eq!(result.status.code(), Some(2), "{}", report(&result));
        assert!(result.stdout.is_empty());
        assert!(report(&result).contains("invalid type"));
    }
}

#[test]
fn a_pnpm_upgrade_preserves_the_new_resolvers_peers_and_mainline_additions() {
    let dir = tempfile::tempdir().unwrap();
    let base = json!({"lockfileVersion":"9.0",
        "importers":{".":{"dependencies":{"widget":{"specifier":"1.0.0","version":"1.0.0"}}}},
        "packages":{"widget@1.0.0":{"resolution":{"integrity":"sha512-widget"},"peerDependencies":{"host":"*"},"peerDependenciesMeta":{"host":{"optional":true}}}},
        "snapshots":{"widget@1.0.0":{}}});
    let mut main = base.clone();
    main["importers"]["."]["dependencies"]["extra"] =
        json!({"specifier":"1.0.0","version":"1.0.0"});
    main["packages"]["extra@1.0.0"] = json!({"resolution":{"integrity":"sha512-extra"}});
    main["snapshots"]["extra@1.0.0"] = json!({});
    let mut upgrade = base.clone();
    let bound = "1.0.0(host@2.0.0)";
    upgrade["importers"]["."]["dependencies"]["widget"]["version"] = json!(bound);
    upgrade["packages"]["host@2.0.0"] = json!({"resolution":{"integrity":"sha512-host"}});
    upgrade["snapshots"] =
        json!({"host@2.0.0":{},"widget@1.0.0(host@2.0.0)":{"dependencies":{"host":"2.0.0"}}});
    for (name, doc) in [("base", base), ("main", main), ("upgrade", upgrade)] {
        fs::write(dir.path().join(name), doc.to_string()).unwrap();
    }
    let older = json!({"packageManager":"pnpm@10.33.2"});
    let context = json!({
        "target":"ours",
        "manifests":{".":{"packageManager":"pnpm@12.21.0","dependencies":{"widget":"1.0.0","extra":"1.0.0"}}},
        "configurations":[older,older,{"packageManager":"pnpm@12.21.0"}],
        "configuration":{"linkWorkspacePackages":false,"pmOnFail":"ignore"}, "patches":{}
    });
    fs::write(dir.path().join("context.json"), context.to_string()).unwrap();
    let out = Command::new(CLI)
        .current_dir(dir.path())
        .args([
            "merge",
            "base",
            "main",
            "upgrade",
            "--context",
            "context.json",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", report(&out));
    let merged = graph(&out.stdout);
    let deps = &merged["importers"]["."]["dependencies"];
    assert_eq!(deps["widget"]["version"], bound);
    assert_eq!(deps["extra"]["version"], "1.0.0");
    assert_eq!(
        merged["snapshots"]["widget@1.0.0(host@2.0.0)"]["dependencies"]["host"],
        "2.0.0"
    );
}

#[test]
fn help_version_and_usage_errors_work_outside_a_repository() {
    let dir = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        Command::new(CLI)
            .args(args)
            .current_dir(dir.path())
            .output()
            .unwrap()
    };
    let help = run(&["--help"]);
    let bare = run(&[]);
    assert!(help.status.success() && bare.status.success());
    assert!(!help.stdout.is_empty());
    assert_eq!(bare.stdout, help.stdout);
    assert!(bare.stderr.is_empty());
    for name in ["merge", "converge", "repair", "validate"] {
        let out = run(&[name, "--help"]);
        assert!(out.status.success());
        let alias = run(&["help", name]);
        assert!(alias.status.success());
        assert_eq!(alias.stdout, out.stdout);
        assert!(
            String::from_utf8(out.stdout)
                .unwrap()
                .contains(&format!("locksmith {name} "))
        );
        assert!(out.stderr.is_empty());
    }
    let version = run(&["--version"]);
    assert!(version.status.success());
    assert_eq!(
        String::from_utf8(version.stdout).unwrap().trim(),
        format!("locksmith {}", env!("CARGO_PKG_VERSION"))
    );
    let invalid = run(&["merge"]);
    assert_eq!(invalid.status.code(), Some(2));
    assert!(invalid.stdout.is_empty());
    let invalid_stderr = String::from_utf8(invalid.stderr).unwrap();
    assert!(invalid_stderr.contains("<BASE>"), "{invalid_stderr}");
    assert!(invalid_stderr.contains("<OURS>"), "{invalid_stderr}");
    assert!(invalid_stderr.contains("<THEIRS>"), "{invalid_stderr}");
    let typo = run(&["converg"]);
    assert_eq!(typo.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&typo.stderr).contains("converge"));
    for args in [
        &["converg"][..],
        &["merge", "base", "ours", "theirs", "--allow-network"][..],
        &["driver", "run", "base", "ours", "theirs"][..],
    ] {
        let invalid = run(args);
        assert_eq!(invalid.status.code(), Some(2));
        assert!(invalid.stdout.is_empty());
        assert!(!invalid.stderr.is_empty());
    }
}

#[cfg(target_os = "linux")]
#[test]
fn ordinary_merge_accepts_non_utf8_file_paths() {
    use std::os::unix::ffi::OsStrExt;
    let root = tempfile::tempdir().unwrap();
    let path = root
        .path()
        .join(std::ffi::OsStr::from_bytes(b"lock-\xff.yaml"));
    let lock = b"lockfileVersion: '9.0'\nimporters: {'.': {}}\n";
    fs::write(&path, lock).unwrap();
    let out = Command::new(CLI)
        .arg("merge")
        .args([&path; 3])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", report(&out));
    assert_eq!(out.stdout, lock);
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

#[test]
fn git_driver_uses_the_declaration_emitted_by_read_package() {
    for declared in [">=1.0.0", "^1.0.0"] {
        let repo = Repo::new();
        repo.write(".pnpmfile.cjs", "module.exports = { hooks: { readPackage(pkg) { if (pkg.name === 'web') pkg.devDependencies.right = '^1.0.0'; return pkg } } };\n");
        let manifest = repo.git(&["show", "HEAD:apps/web/package.json"]);
        repo.write(
            "apps/web/package.json",
            &manifest.replace("^1.0.0", declared),
        );
        let mut lock = graph(repo.git(&["show", "HEAD:pnpm-lock.yaml"]).as_bytes());
        lock["pnpmfileChecksum"] = json!("sha256-McXv0B4PcDHSHgRXsRN9U0EvPmvebHoGV0LZHCcQUS0=");
        repo.write("pnpm-lock.yaml", &lock.to_string());
        repo.commit("record the dependency declaration emitted by readPackage");
        repo.git(&["branch", "-f", "topic", "HEAD"]);
        pin_right(&repo, "1.1.0");
        repo.commit("main pin");
        repo.git(&["switch", "topic"]);
        pin_right(&repo, "1.2.0");
        repo.commit("topic pin");
        repo.git(&["switch", "main"]);
        let out = repo.cmd("git", &["merge", "--no-commit", "topic"]);
        assert!(out.status.success(), "{}", report(&out));
        let merged = graph(repo.git(&["show", ":pnpm-lock.yaml"]).as_bytes());
        assert_eq!(
            merged["importers"]["apps/web"]["devDependencies"]["right"]["specifier"],
            "^1.0.0"
        );
    }
}

#[test]
fn driver_prefers_default_branch_pins_in_either_merge_direction() {
    let r = Repo::new();
    r.git(&["branch", "-m", "trunk"]);
    pin_right(&r, "1.1.0");
    r.commit("trunk pin");
    r.git(&["update-ref", "refs/remotes/origin/trunk", "HEAD"]);
    r.git(&[
        "symbolic-ref",
        "refs/remotes/origin/HEAD",
        "refs/remotes/origin/trunk",
    ]);
    r.git(&["switch", "topic"]);
    pin_right(&r, "1.2.0");
    r.commit("topic pin");
    for (branch, incoming) in [("topic", "trunk"), ("trunk", "topic")] {
        r.git(&["switch", branch]);
        r.git(&["merge", "--no-commit", incoming]);
        let lock = graph(r.git(&["show", ":pnpm-lock.yaml"]).as_bytes());
        assert_eq!(
            lock["importers"]["apps/web"]["devDependencies"]["right"]["version"],
            "1.1.0"
        );
        r.git(&["merge", "--abort"]);
    }

    r.git(&[
        "config",
        "--local",
        "locksmith.mainline",
        "refs/heads/topic",
    ]);
    r.git(&["switch", "trunk"]);
    r.git(&["merge", "--no-commit", "topic"]);
    let lock = graph(r.git(&["show", ":pnpm-lock.yaml"]).as_bytes());
    assert_eq!(
        lock["importers"]["apps/web"]["devDependencies"]["right"]["version"],
        "1.2.0"
    );
    r.git(&["merge", "--abort"]);

    r.git(&[
        "config",
        "--local",
        "locksmith.mainline",
        "refs/heads/missing",
    ]);
    let result = r.cmd("git", &["merge", "--no-commit", "topic"]);
    assert!(!result.status.success());
    assert!(report(&result).contains("invalid locksmith.mainline \"refs/heads/missing\""));
}

#[test]
fn driver_prefers_ours_without_a_mainline() {
    let r = Repo::new();
    pin_right(&r, "1.1.0");
    r.commit("main pin");
    r.git(&["branch", "master"]);
    r.git(&["switch", "topic"]);
    pin_right(&r, "1.2.0");
    r.commit("topic pin");

    r.git(&["merge", "--no-commit", "main"]);
    let lock = graph(r.git(&["show", ":pnpm-lock.yaml"]).as_bytes());
    assert_eq!(
        lock["importers"]["apps/web"]["devDependencies"]["right"]["version"],
        "1.2.0"
    );
}

#[test]
fn rebase_replays_each_commit_against_its_own_parent() {
    let r = Repo::new();
    r.side("ours");
    pin_right(&r, "1.1.0");
    r.commit("main changes left and pins right");
    r.git(&["switch", "topic"]);
    pin_right(&r, "1.2.0");
    r.write("one", "keep first commit");
    r.commit("compatible pin");
    r.side("theirs");
    r.commit("require right 3");
    r.git(&["rebase", "main"]);
    let first = graph(r.git(&["show", "HEAD^:pnpm-lock.yaml"]).as_bytes());
    assert_eq!(
        first["importers"]["apps/web"]["devDependencies"]["right"]["version"],
        "1.1.0"
    );
    assert_both(graph(r.git(&["show", "HEAD:pnpm-lock.yaml"]).as_bytes()));
}

#[test]
fn rebase_reports_conflicted_manifest_and_retains_lock_stages() {
    let r = Repo::new();
    r.branches(|r, side| {
        let manifest = fs::read_to_string(r.0.path().join("apps/web/package.json")).unwrap();
        r.write(
            "apps/web/package.json",
            &manifest.replace("\"web\"", &format!("\"{side}\"")),
        );
    });
    r.git(&["switch", "topic"]);
    let result = r.cmd("git", &["rebase", "main"]);
    assert!(!result.status.success());
    assert!(report(&result).contains("apps/web/package.json"));
    assert_eq!(
        r.git(&["ls-files", "-u", "--", "pnpm-lock.yaml"])
            .lines()
            .count(),
        3
    );
}

#[test]
fn clean_text_fallback_still_requires_manual_acceptance() {
    let r = Repo::new();
    let path = "pnpm-lock.yaml";
    let original = r.git(&["show", "HEAD:pnpm-lock.yaml"]);
    let baseline = format!("# header\n\n{original}\n\n# footer\n");
    r.write(path, &baseline);
    r.commit("separate header and footer");
    r.git(&["branch", "-f", "topic", "HEAD"]);
    r.branches(|r, side| {
        let content = match side {
            "ours" => baseline.replace("# header", "# local header"),
            _ => baseline.replace("# footer", "# incoming footer"),
        };
        r.write(path, &content);
    });
    let result = r.cmd("git", &["merge", "--no-edit", "topic"]);
    assert!(!result.status.success());
    assert!(report(&result).contains("text merged cleanly"));
    let expected = baseline
        .replace("# header", "# local header")
        .replace("# footer", "# incoming footer");
    assert_eq!(fs::read_to_string(r.0.path().join(path)).unwrap(), expected);
    assert_eq!(r.git(&["ls-files", "-u", "--", path]).lines().count(), 3);
}

#[test]
fn repair_skips_undecodable_parent_locks_but_requires_readable_git_objects() {
    let repo = Repo::new();
    let file = "pnpm-lock.yaml";
    let donor = repo.git(&["rev-parse", "HEAD"]);
    let original = repo.git(&["show", "HEAD:pnpm-lock.yaml"]);
    let mut damaged = graph(original.as_bytes());
    damaged["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("left@1.0.0")
        .unwrap();
    repo.write(file, &damaged.to_string());
    repo.git(&["add", file]);
    let tree = repo.git(&["write-tree"]);
    let repair = |first: &str| {
        let merge = repo.git(&[
            "commit-tree",
            tree.trim(),
            "-p",
            first,
            "-p",
            donor.trim(),
            "-m",
            "damaged merge",
        ]);
        repo.cmd(CLI, &["repair", merge.trim()])
    };

    fs::write(repo.0.path().join(file), [0xff]).unwrap();
    repo.commit("undecodable parent");
    let first = repo.git(&["rev-parse", "HEAD"]);
    let recovered = repair(first.trim());
    assert!(recovered.status.success(), "{}", report(&recovered));
    assert_eq!(graph(&recovered.stdout), graph(original.as_bytes()));
    let warning = String::from_utf8_lossy(&recovered.stderr);
    assert!(
        warning.contains(first.trim()) && warning.contains("utf-8"),
        "{warning}"
    );

    repo.write(file, "absent from the Git object database");
    let missing = repo.git(&["hash-object", file]);
    repo.git(&[
        "update-index",
        "--cacheinfo",
        "100644",
        missing.trim(),
        file,
    ]);
    let incomplete = repo.git(&["write-tree", "--missing-ok"]);
    let first = repo.git(&["commit-tree", incomplete.trim(), "-m", "unavailable blob"]);
    let failed = repair(first.trim());
    assert!(
        !failed.status.success() && failed.stdout.is_empty(),
        "{}",
        report(&failed)
    );
    assert!(
        String::from_utf8_lossy(&failed.stderr).contains(missing.trim()),
        "{}",
        report(&failed)
    );
}

#[test]
fn repair_uses_the_selected_commit_and_recovers_a_missing_parent_record() {
    let repo = Repo::new();
    let original = repo.git(&["show", "HEAD:pnpm-lock.yaml"]);
    let mut damaged: Value = serde_json::from_str(&original).unwrap();
    damaged["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("left@1.0.0")
        .unwrap();
    repo.write("pnpm-lock.yaml", &damaged.to_string());
    repo.commit("drop one live snapshot");
    repo.write("package.json", "{unfinished");
    repo.write("pnpm-lock.yaml", "working tree edits");
    let out = repo.cmd(CLI, &["repair"]);
    assert!(out.status.success(), "{}", report(&out));
    assert_eq!(graph(&out.stdout), graph(original.as_bytes()));
    assert_eq!(
        fs::read(repo.0.path().join("pnpm-lock.yaml")).unwrap(),
        b"working tree edits"
    );
    let out = repo.cmd(CLI, &["repair", "HEAD^"]);
    assert!(out.status.success(), "{}", report(&out));
    assert_eq!(out.stdout, original.as_bytes());

    // The current HEAD supplies credentials only when the selected revision needs a registry.
    let member = repo.git(&["show", "HEAD:apps/web/package.json"]);
    fs::write(repo.0.path().join(".npmrc"), [0xff]).unwrap();
    repo.commit("change current credentials after the damaged revision");
    repo.write(
        "context.json",
        &json!({"manifests":{".":{}, "apps/web":serde_json::from_str::<Value>(&member).unwrap()}})
            .to_string(),
    );
    for args in [
        &["repair", "HEAD^", "--allow-network"][..],
        &[
            "repair",
            "HEAD^",
            "--context",
            "context.json",
            "--allow-network",
        ],
    ] {
        let out = repo.cmd(CLI, args);
        assert!(out.status.success(), "{}", report(&out));
        assert_eq!(graph(&out.stdout), graph(original.as_bytes()));
    }
}

#[test]
fn repair_uses_the_recorded_pnpm_version_for_workspace_configuration() {
    let repo = Repo::new();
    let project = repo.git(&["show", "HEAD:pnpm-lock.yaml"]);
    let version = "12.15.0";
    let lock = with_recorded_manager(version, &project);
    repo.write(
        "package.json",
        &json!({"devEngines": {"packageManager": {"name": "pnpm", "version": version, "onFail": "download"}}}).to_string(),
    );
    repo.write(".npmrc", "auto-install-peers=false\n");
    repo.write("pnpm-lock.yaml", &lock);
    repo.commit("record pnpm in the lock alongside a legacy setting");

    let out = repo.cmd(CLI, &["repair"]);
    assert!(out.status.success(), "{}", report(&out));
    assert_eq!(out.stdout, lock.as_bytes());
}

#[test]
fn repair_uses_merge_parents_to_resolve_a_conflicting_snapshot() {
    const LOCK: &str = "pnpm-lock.yaml";
    let repo = Repo::new();
    repo.write("package.json", "{}");
    repo.write("pnpm-workspace.yaml", "packages: ['apps/*']\n");
    repo.write(".npmrc", "auto-install-peers=false\n");
    repo.write("apps/web/package.json", "{}");
    repo.write(
        LOCK,
        &with_recorded_manager(
            "12.15.0",
            "lockfileVersion: '9.0'\nimporters:\n  .: {}\n  apps/web: {}\n",
        ),
    );
    repo.commit("start without widget");
    repo.git(&["branch", "-f", "topic", "HEAD"]);

    let snapshot =
        |version: &str| format!("  widget@1.0.0:\n    dependencies:\n      child: {version}\n");
    let lock = |version: &str, snapshots: &str| {
        let project = format!(
            "# preserve the merged lock's formatting\n\
lockfileVersion: '9.0'\n\
importers:\n  .: {{}}\n  apps/web:\n    dependencies:\n      widget: {{specifier: 1.0.0, version: 1.0.0}}\n\
packages:\n  child@1.0.0: {{resolution: {{integrity: sha512-child-one}}}}\n  child@2.0.0: {{resolution: {{integrity: sha512-child-two}}}}\n  widget@1.0.0: {{resolution: {{integrity: sha512-widget}}}}\n\
snapshots:\n  child@1.0.0: {{}}\n  child@2.0.0: {{}}\n{snapshots}"
        );
        with_recorded_manager(version, &project)
    };
    let ours = snapshot("1.0.0");
    let theirs = snapshot("2.0.0");
    for (branch, snapshot) in [("main", &ours), ("topic", &theirs)] {
        repo.git(&["switch", branch]);
        repo.write(
            "apps/web/package.json",
            r#"{"dependencies":{"widget":"1.0.0"}}"#,
        );
        repo.write(LOCK, &lock("12.15.0", snapshot));
        repo.commit(branch);
    }
    repo.git(&["switch", "main"]);
    repo.git(&["merge", "-s", "ours", "--no-commit", "topic"]);
    repo.write("package.json", r#"{"packageManager":"pnpm@12.16.0"}"#);
    let damaged = lock("12.16.0", &format!("{theirs}{ours}"));
    repo.write(LOCK, &damaged);
    repo.commit("keep both snapshots in the merge result");
    let out = repo.cmd(CLI, &["repair"]);
    assert!(out.status.success(), "{}", report(&out));
    assert_eq!(out.stdout, lock("12.16.0", &ours).as_bytes());
    assert_eq!(repo.git(&["show", "HEAD:pnpm-lock.yaml"]), damaged);

    repo.write("package.json", r#"{"packageManager":"pnpm@12.17.0"}"#);
    repo.git(&["commit", "-a", "--amend", "--no-edit"]);
    let out = repo.cmd(CLI, &["repair"]);
    assert_eq!(out.status.code(), Some(1), "{}", report(&out));
    assert!(out.stdout.is_empty());
    assert!(
        report(&out).contains("bootstrap graph does not match the declared pnpm@12.17.0"),
        "{}",
        report(&out)
    );
}

#[test]
fn repair_reports_bootstrap_errors_before_loading_parent_projects() {
    let repo = Repo::new();
    let project = "lockfileVersion: '9.0'\nimporters: {.: {}}\n";
    repo.git(&["rm", "package.json"]);
    repo.write("pnpm-workspace.yaml", "packages: []\n");
    repo.write("pnpm-lock.yaml", &with_recorded_manager("12.18.0", project));
    repo.commit("record a lock without a manifest");
    repo.write("package.json", r#"{"packageManager":"pnpm@12.21.0"}"#);
    repo.write("pnpm-lock.yaml", &with_recorded_manager("12.20.0", project));
    repo.commit("restore the manifest with a different manager");

    let out = repo.cmd(CLI, &["repair"]);
    assert_eq!(out.status.code(), Some(1), "{}", report(&out));
    assert!(out.stdout.is_empty());
    assert!(
        report(&out).contains("bootstrap graph does not match the declared pnpm@12.21.0"),
        "{}",
        report(&out)
    );
}

#[test]
fn repair_reports_ambiguous_duplicates_without_emitting_yaml() {
    let repo = Repo::new();
    repo.write("pnpm-lock.yaml", "lockfileVersion: '9.0'\nimporters: {}\nsnapshots:\n  x@1.0.0: {}\n  x@1.0.0: {dependencies: {y: 2.0.0}}\n");
    repo.commit("ambiguous duplicate");
    let out = repo.cmd(CLI, &["repair"]);
    assert_eq!(out.status.code(), Some(1), "{}", report(&out));
    assert!(out.stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).contains("x@1.0.0"));
}

#[test]
fn repair_and_converge_honor_ignored_pnpmfiles_and_legacy_resolutions() {
    let repo = Repo::new();
    let original = repo.git(&["show", "HEAD:pnpm-lock.yaml"]);
    repo.write(".npmrc", "ignore-pnpmfile=true\n");
    repo.write(".pnpmfile.cjs", "module.exports = { hooks: {} };\n");
    repo.commit("ignore the workspace hook");
    let check = |expected: &str| {
        for args in [["repair", "HEAD"], ["converge", "HEAD"]] {
            let out = repo.cmd(CLI, &args);
            assert!(out.status.success(), "{}", report(&out));
            assert_eq!(out.stdout, expected.as_bytes());
        }
    };
    check(&original);

    repo.write(
        "package.json",
        &json!({"private":true,"packageManager":"pnpm@10.34.9",
            "resolutions":{"left":"2.0.0","right":"^1.0.0"},
            "pnpm":{"overrides":{"left":"1.0.0"}}})
        .to_string(),
    );
    let mut lock: Value = serde_json::from_str(&original).unwrap();
    lock["overrides"] = json!({"left":"1.0.0","right":"^1.0.0"});
    let text = lock.to_string();
    repo.write("pnpm-lock.yaml", &text);
    repo.commit("use legacy resolutions with an explicit override");
    check(&text);
}

#[test]
fn workspace_globs_can_contain_a_slash_in_a_character_class() {
    let repo = Repo::new();
    repo.write("pnpm-workspace.yaml", "packages: ['apps/[v/w]eb']\n");
    repo.commit("select web through a character class");
    for args in [["repair", "HEAD"], ["validate", "--workspace"]] {
        let out = repo.cmd(CLI, &args);
        assert!(out.status.success(), "{}", report(&out));
        if args[0] == "repair" {
            assert!(graph(&out.stdout)["importers"].get("apps/web").is_some());
        }
    }
}

#[test]
fn workspace_walks_follow_the_runners_character_class_semantics() {
    let repo = Repo::new();
    let names = ["web", "veb", "[v/w]eb", "fo/bar", "foobar", "foabar"];
    for (index, name) in names.iter().enumerate() {
        repo.write(
            &format!("apps/{name}/package.json"),
            &json!({"name":format!("pkg{index}")}).to_string(),
        );
    }
    let ordinary = ["web", "veb", "foobar", "foabar"];
    let bounded = &["apps/[v/w]eb", "apps/fo[o/a]bar"][..];
    let recursive = &["apps/**/[v/w]eb", "apps/**/fo[o/a]bar"][..];
    let excluded = &["apps/**", "!apps/[v/w]eb", "!apps/fo[o/a]bar"][..];
    let grouped = &["apps/{[v/w]eb,absent}", "apps/{fo[o/a]bar,absent}"][..];
    // Expected members from pnpm install --lockfile-only at the indicated releases.
    for (version, patterns, expected) in [
        ("10.5.2", bounded, &ordinary[..]),
        ("10.6.0", bounded, &names[..]),
        ("10.34.9", &["apps/{[a/../b],web}"], &[][..]),
        ("11.28.12", bounded, &names[..]),
        ("9.15.9", recursive, &names[..]),
        ("12.14.0", bounded, &ordinary[..]),
        ("12.15.0", bounded, &[][..]),
        ("12.21.0", recursive, &ordinary[..]),
        ("12.21.0", excluded, &["[v/w]eb", "fo/bar"][..]),
        ("12.21.0", grouped, &ordinary[..]),
    ] {
        repo.write(
            "package.json",
            &json!({"packageManager":format!("pnpm@{version}")}).to_string(),
        );
        repo.write(
            "pnpm-workspace.yaml",
            &json!({"packages":patterns,"pmOnFail":"ignore"}).to_string(),
        );
        let mut lock = json!({"lockfileVersion":"9.0","importers":{".":{}}});
        for name in expected {
            lock["importers"][format!("apps/{name}")] = json!({});
        }
        repo.write("pnpm-lock.yaml", &lock.to_string());
        let out = repo.cmd(CLI, &["validate", "--workspace"]);
        assert!(
            out.status.success(),
            "{version} {patterns:?}: {}",
            report(&out)
        );
    }
}

#[test]
fn pnpm10_normalizes_parent_segments_before_matching_workspace_globs() {
    let repo = Repo::new();
    repo.write("pnpm-workspace.yaml", "packages: ['apps/[a/../b]']\n");
    repo.write("apps/b]/package.json", r#"{"name":"b"}"#);
    let lock = "lockfileVersion: '9.0'\nimporters: {.: {}, 'apps/b]': {}}\n";
    repo.write("pnpm-lock.yaml", lock);
    repo.commit("record the directory selected by pnpm 10.34.9");
    let validated = repo.cmd(CLI, &["validate", "--workspace"]);
    assert!(validated.status.success(), "{}", report(&validated));
    let repaired = repo.cmd(CLI, &["repair", "HEAD"]);
    assert!(repaired.status.success(), "{}", report(&repaired));
    assert_eq!(repaired.stdout, lock.as_bytes());
}

#[test]
fn pnpm10_negated_classes_do_not_select_the_literal_bracket_path() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_input(root, "package.json", r#"{"packageManager":"pnpm@10.34.9"}"#);
    write_input(root, "pnpm-workspace.yaml", "packages: ['apps/[!v/w]eb']\n");
    for path in ["apps/xeb", "apps/veb", "apps/web", "apps/[!v/w]eb"] {
        write_input(root, &format!("{path}/package.json"), "{}");
    }
    // pnpm 10.34.9 selects xeb and the root for this pattern.
    write_input(
        root,
        "pnpm-lock.yaml",
        "lockfileVersion: '9.0'\nimporters: {.: {}, apps/xeb: {}}\n",
    );
    check_workspace(root, 0, "negated character class");
}

#[test]
fn normalized_workspace_globs_and_pnpm_manifest_formats_keep_healthy_importers() {
    let repo = Repo::new();
    let lock = repo.git(&["show", "HEAD:pnpm-lock.yaml"]);
    let web = repo.git(&["show", "HEAD:apps/web/package.json"]);
    repo.write(
        "pnpm-workspace.yaml",
        "packages: ['{apps,libs}/tmp/.././*']\n",
    );
    repo.write(
        "package.json",
        "\u{feff}{\"packageManager\":\"pnpm@10.34.9\"}",
    );
    repo.write("apps/web/package.json", &format!("\u{feff}{web}"));
    repo.write(
        "apps/web/package.json5",
        "// JSON5\n{name:'web',dependencies:{left:'1.0.0'},devDependencies:{right:'^1.0.0'},}",
    );
    repo.write("apps/web/package.yaml", "invalid: [");
    repo.commit("multiple manifest formats");
    for args in [["repair", "HEAD"], ["converge", "HEAD"]] {
        let out = repo.cmd(CLI, &args);
        assert!(out.status.success(), "{}", report(&out));
        assert_eq!(out.stdout, lock.as_bytes());
    }

    // The working tree and Git revision can use different manifest formats.
    repo.git(&["rm", "apps/web/package.json"]);
    let out = repo.cmd(CLI, &["converge", "HEAD"]);
    assert!(out.status.success(), "{}", report(&out));
    assert_eq!(out.stdout, lock.as_bytes());
    repo.commit("use JSON5");
    repo.git(&["rm", "apps/web/package.json5", "package.json"]);
    repo.write("package.yaml", "packageManager: pnpm@10.34.9\n");
    repo.write(
        "apps/web/package.yaml",
        "name: web\ndependencies: {left: 1.0.0}\ndevDependencies: {right: ^1.0.0}\n",
    );
    repo.commit("use YAML");
    for args in [["repair", "HEAD"], ["converge", "HEAD^"]] {
        let out = repo.cmd(CLI, &args);
        assert!(out.status.success(), "{}", report(&out));
        assert_eq!(out.stdout, lock.as_bytes());
    }
}

#[test]
fn repair_keeps_the_active_hooks_dependencies() {
    let repo = Repo::new();
    repo.write("package.json", r#"{"packageManager":"pnpm@12.21.0"}"#);
    repo.write(
        ".pnpmfile.mjs",
        "export const hooks = { readPackage(pkg) {return pkg} }\n",
    );
    repo.write(".pnpmfile.cjs", "module.exports = {};\n");
    // pnpm 12 records the SHA-256 of the selected .mjs hook.
    let mut lock: Value =
        serde_json::from_str(&repo.git(&["show", "HEAD:pnpm-lock.yaml"])).unwrap();
    lock["pnpmfileChecksum"] = json!("sha256-hcrgxuD4yzd6wArCpuECMwsXbpMreZHhRY4a0MX/XXA=");
    repo.write("pnpm-lock.yaml", &lock.to_string());
    repo.commit("record active hook");
    let out = repo.cmd(CLI, &["repair", "HEAD"]);
    assert!(out.status.success(), "{}", report(&out));

    repo.write(
        "apps/web/package.json",
        r#"{"name":"web","dependencies":{"left":"1.0.0"}}"#,
    );
    repo.commit("static declarations differ from the locked importer");
    let out = repo.cmd(CLI, &["repair", "HEAD"]);
    assert!(out.status.success(), "{}", report(&out));
    assert!(
        graph(&out.stdout)["importers"]["apps/web"]
            .get("devDependencies")
            .is_none()
    );
}

#[test]
fn repair_uses_the_hook_setting_supported_by_each_pnpm_version() {
    let repo = Repo::new();
    let lock: Value = serde_json::from_str(&repo.git(&["show", "HEAD:pnpm-lock.yaml"])).unwrap();
    repo.write(".pnpmfile.cjs", "module.exports = { hooks: {} };\n");

    // The checksums and active hooks below come from native pnpm lockfiles.
    const MD5: &str = "sfyfo37yjh2vk573iqozpdqqfa";
    const SHA256: &str = "sha256-dS522kUCN9FHUHk8JODaJjlMeNKVaNv8hwk1JhcGjEY=";
    let sources = [
        ("manifest", "", ""),
        ("npmrc", "ignore-pnpmfile=true\n", ""),
        (
            "npmrc inline comments",
            "ignore-pnpmfile=true ; disable the hook\nignore-pnpmfile=false # keep the hook\n",
            "",
        ),
        ("workspace YAML", "", "ignorePnpmfile: true\n"),
        (
            "workspace YAML over npmrc",
            "ignore-pnpmfile=true\n",
            "ignorePnpmfile: false\n",
        ),
    ];
    for (version, checksum, active_hooks) in [
        ("10.34.9", SHA256, [true, false, true, false, true]),
        ("9.15.9", MD5, [true, false, true, true, false]),
        ("10.5.0", SHA256, [true, false, true, true, false]),
        ("10.6.0", SHA256, [true, false, true, false, true]),
        ("11.0.0", SHA256, [true, true, true, false, true]),
        ("12.21.0", SHA256, [true, true, true, false, true]),
    ] {
        repo.write(
            "package.json",
            &json!({"private":true,"packageManager":format!("pnpm@{version}"),
                "pnpm":{"ignorePnpmfile":true}})
            .to_string(),
        );
        for ((source, npmrc, yaml), active) in sources.into_iter().zip(active_hooks) {
            repo.write(".npmrc", npmrc);
            repo.write(
                "pnpm-workspace.yaml",
                &format!("packages: ['apps/*']\npmOnFail: ignore\n{yaml}"),
            );
            let mut recorded = lock.clone();
            if active {
                recorded["pnpmfileChecksum"] = json!(checksum);
            }
            let text = recorded.to_string();
            repo.write("pnpm-lock.yaml", &text);
            repo.commit("record the effective pnpm hook");
            let out = repo.cmd(CLI, &["repair", "HEAD"]);
            assert!(
                out.status.success(),
                "{version}, {source}: {}",
                report(&out)
            );
            assert_eq!(out.stdout, text.as_bytes());
        }
    }
}

#[test]
fn stale_candidate_settings_are_reported_even_when_the_two_locks_match() {
    let repo = Repo::new();
    repo.write(
        "pnpm-workspace.yaml",
        "packages: ['apps/*']\npeersSuffixMaxLength: 32\n",
    );
    repo.commit("change only the suffix length");
    for args in [["converge", "HEAD"], ["repair", "HEAD"]] {
        let out = repo.cmd(CLI, &args);
        assert!(!out.status.success());
        assert!(out.stdout.is_empty());
        assert!(
            report(&out).contains("peersSuffixMaxLength"),
            "{}",
            report(&out)
        );
    }
}

#[test]
fn reading_a_partial_clone_leaves_unrelated_historical_blobs_on_the_remote() {
    check_partial_clone(false);
}

#[test]
fn converge_reads_missing_manifests_from_a_filter_only_remote() {
    check_partial_clone(true);
}

#[test]
fn a_blobless_clone_fetches_missing_workspace_manifests_together() {
    let source = Repo::new();
    let manifests = |version: &str| {
        for i in 0..12 {
            source.write(
                &format!("apps/pkg{i}/package.json"),
                &json!({"name":format!("pkg{i}"),"version":version}).to_string(),
            );
        }
    };
    manifests("1.0.0");
    source.commit("add workspace packages");
    let baseline = source.git(&["rev-parse", "HEAD"]);
    manifests("2.0.0");
    source.commit("change all workspace manifests");
    source.git(&["config", "uploadpack.allowFilter", "true"]);
    let clone = Repo(tempfile::tempdir().unwrap());
    source.git(&[
        "clone",
        "--no-local",
        "--filter=blob:none",
        source.0.path().to_str().unwrap(),
        clone.0.path().to_str().unwrap(),
    ]);
    let trace = clone.0.path().join("trace.jsonl");
    let result = Command::new(CLI)
        .current_dir(clone.0.path())
        .env("GIT_TRACE2_EVENT", &trace)
        .env("GIT_NO_LAZY_FETCH", "0")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["repair", baseline.trim()])
        .output()
        .unwrap();
    assert!(result.status.success(), "{}", report(&result));
    assert!(
        graph(&result.stdout)["importers"]
            .get("apps/pkg11")
            .is_some()
    );
    let events = fs::read_to_string(trace).unwrap();
    let sessions = events
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|e| e["event"] == "cmd_name" && e["name"] == "upload-pack")
        .count();
    assert_eq!(
        sessions, 1,
        "server sessions needed to retrieve twelve manifests"
    );
}

fn check_partial_clone(multiple_remotes: bool) {
    let repo = Repo::new();
    repo.write("unrelated/src.txt", "old source");
    repo.write("excluded/package.json", r#"{"name":"unused-old"}"#);
    repo.commit("baseline files");
    let baseline = repo.git(&["rev-parse", "HEAD"]);
    let other = repo.git(&["rev-parse", "HEAD:unrelated/src.txt"]);
    let excluded = repo.git(&["rev-parse", "HEAD:excluded/package.json"]);
    // All three historical blobs are missing after a blobless checkout.
    repo.write(
        "apps/web/package.json",
        &repo
            .git(&["show", "HEAD:apps/web/package.json"])
            .replace("web", "renamed"),
    );
    repo.write("unrelated/src.txt", "new source");
    repo.write("excluded/package.json", r#"{"name":"unused-new"}"#);
    repo.commit("change both members and unrelated files");
    repo.git(&["config", "uploadpack.allowFilter", "true"]);
    let clone = Repo(tempfile::tempdir().unwrap());
    let origin = repo.0.path().to_str().unwrap();
    repo.git(&[
        "clone",
        "--no-local",
        "--filter=blob:none",
        origin,
        clone.0.path().to_str().unwrap(),
    ]);
    if multiple_remotes {
        let empty = repo.0.path().join(".git/empty.git");
        let empty = empty.to_str().unwrap();
        repo.git(&["init", "--bare", empty]);
        clone.git(&["config", "--unset", "remote.origin.promisor"]);
        clone.git(&["remote", "add", "empty", empty]);
        clone.git(&["config", "remote.empty.promisor", "true"]);

        // Both remotes lack the manifest until origin points back to the source.
        clone.git(&["remote", "set-url", "origin", empty]);
        let failed = clone.cmd(CLI, &["converge", baseline.trim()]);
        assert!(!failed.status.success());
        assert!(failed.stdout.is_empty());
        clone.git(&["remote", "set-url", "origin", origin]);
    }
    let result = clone.cmd(CLI, &["converge", baseline.trim()]);
    assert!(result.status.success(), "{}", report(&result));
    let missing = clone.git(&["rev-list", "--objects", "--missing=print", baseline.trim()]);
    for oid in [other, excluded] {
        assert!(
            missing
                .lines()
                .any(|line| line.strip_prefix('?') == Some(oid.trim()))
        );
    }
}

#[test]
fn validate_checks_a_standalone_lockfile_without_writing_it() {
    let dir = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        Command::new(CLI)
            .current_dir(dir.path())
            .args(args)
            .output()
            .unwrap()
    };
    let valid = "\
lockfileVersion: '9.0'
importers:
  .:
    dependencies:
      foo:
        specifier: 1.0.0
        version: 1.0.0
packages:
  foo@1.0.0:
    resolution: {tarball: https://example.org/foo-1.0.0.tgz}
snapshots:
  foo@1.0.0: {}
";
    let default_file = dir.path().join("pnpm-lock.yaml");
    fs::write(&default_file, valid).unwrap();
    let ok = run(&["validate"]);
    assert_eq!(ok.status.code(), Some(0), "{}", report(&ok));
    assert!(ok.stdout.is_empty() && ok.stderr.is_empty());
    assert_eq!(fs::read_to_string(default_file).unwrap(), valid);

    let candidate = dir.path().join("candidate.yaml");
    for (input, status, diagnostic) in [
        (format!("{valid}  foo@1.0.0: {{}}\n"), 1, "duplicate"),
        (
            valid.replace("snapshots:\n  foo@1.0.0: {}", "snapshots: {}"),
            1,
            "missing snapshot foo@1.0.0",
        ),
        (
            "lockfileVersion: '6.0'\n".into(),
            2,
            "unsupported lockfileVersion",
        ),
    ] {
        fs::write(&candidate, &input).unwrap();
        let result = run(&["validate", "candidate.yaml"]);
        assert_eq!(result.status.code(), Some(status), "{}", report(&result));
        assert!(result.stdout.is_empty());
        assert!(String::from_utf8_lossy(&result.stderr).contains(diagnostic));
        assert_eq!(fs::read_to_string(&candidate).unwrap(), input);
    }
    let missing = run(&["validate", "missing.yaml"]);
    assert_eq!(missing.status.code(), Some(2), "{}", report(&missing));
    assert!(missing.stdout.is_empty());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("missing.yaml"));
}

#[test]
fn validate_workspace_detects_manifest_and_membership_drift() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("project");
    let member = root.join("apps/web");
    fs::create_dir_all(root.join("apps/example")).unwrap();
    fs::create_dir_all(&member).unwrap();
    write_input(&root, "package.json", r#"{"private":true}"#);
    write_input(&root, "apps/example/package.json", "{}");
    write_input(
        &root,
        "pnpm-workspace.yaml",
        "packages: ['apps/*', '!apps/example']\n",
    );
    let manifest = member.join("package.json");
    let current = r#"{"dependencies":{"foo":"^1.0.0"}}"#;
    fs::write(&manifest, current).unwrap();
    let lock = "\
lockfileVersion: '9.0'
importers:
  .: {}
  apps/web:
    dependencies:
      foo:
        specifier: ^1.0.0
        version: 1.0.0
packages:
  foo@1.0.0:
    resolution: {tarball: https://example.org/foo-1.0.0.tgz}
snapshots:
  foo@1.0.0: {}
";
    let file = root.join("pnpm-lock.yaml");
    fs::write(&file, lock).unwrap();
    let run = |args: &[&str]| {
        Command::new(CLI)
            .current_dir(dir.path())
            .arg("validate")
            .args(args)
            .arg("project/pnpm-lock.yaml")
            .output()
            .unwrap()
    };
    let check = || run(&["--workspace"]);
    let expect_stale = |diagnostic: &str| {
        let result = check();
        assert_eq!(result.status.code(), Some(1), "{}", report(&result));
        assert!(result.stdout.is_empty());
        assert!(String::from_utf8_lossy(&result.stderr).contains(diagnostic));
    };
    let result = check();
    assert!(result.status.success(), "{}", report(&result));
    assert!(result.stdout.is_empty() && result.stderr.is_empty());

    fs::write(&manifest, current.replace("^1.0.0", "^2.0.0")).unwrap();
    expect_stale("dependency foo");
    assert!(run(&[]).status.success());
    fs::write(&manifest, current).unwrap();

    let new_member = root.join("apps/new");
    fs::create_dir(&new_member).unwrap();
    fs::write(new_member.join("package.yaml"), "name: new\n").unwrap();
    expect_stale("missing importer");
    fs::remove_file(new_member.join("package.yaml")).unwrap();
    fs::remove_file(manifest).unwrap();
    expect_stale("absent project");
    assert_eq!(fs::read_to_string(file).unwrap(), lock);
}

#[test]
fn validate_checks_workspace_members_without_a_root_manifest() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for (name, manifest) in [
        (
            "app",
            r#"{"name":"app","dependencies":{"lib":"workspace:*"}}"#,
        ),
        ("lib", r#"{"name":"lib","version":"1.0.0"}"#),
    ] {
        fs::create_dir(root.join(name)).unwrap();
        fs::write(root.join(name).join("package.json"), manifest).unwrap();
    }
    write_input(root, "pnpm-workspace.yaml", "packages: [app, lib]\n");
    let mut lock = json!({"lockfileVersion":"9.0","importers":{
        "app":{"dependencies":{"lib":{"specifier":"workspace:*","version":"link:../lib"}}},"lib":{}
    }});
    write_input(root, "pnpm-lock.yaml", &lock);
    check_workspace(root, 0, ());

    lock["importers"]["."] = json!({});
    write_input(root, "pnpm-lock.yaml", &lock);
    let result = check_workspace(root, 1, ());
    assert!(String::from_utf8_lossy(&result.stderr).contains("absent project"));
}

#[test]
fn validate_checks_the_member_selected_by_a_workspace_link() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_input(
        root,
        "pnpm-workspace.yaml",
        "packages: [lib, other]\ncatalog: {alias: 'workspace:@local/lib@^1'}\n",
    );
    let member =
        json!({"name":"@local/lib","version":"1.2.0","publishConfig":{"directory":"dist"}});
    fs::create_dir(root.join("lib")).unwrap();
    fs::create_dir(root.join("other")).unwrap();
    write_input(root, "lib/package.json", &member);
    write_input(
        root,
        "other/package.json",
        r#"{"name":"@local/lib","version":"2.0.0"}"#,
    );
    for (name, specifier, target, expected) in [
        ("@local/lib", "workspace:^1", "lib/dist", 0),
        ("@local/lib", "workspace:^1", "other", 1),
        ("alias", "workspace:@local/lib@^1", "lib/dist", 0),
        ("alias", "catalog:", "lib/dist", 0),
        ("alias", "catalog:", "other", 1),
        ("renamed", "workspace:*", "lib/dist", 1),
        ("alias", "workspace:@local/lib@latest", "lib/dist", 0),
        ("alias", "workspace:./lib", "lib", 0),
        ("alias", "workspace:./lib", "other", 1),
        ("alias", "workspace:./unbuilt", "unbuilt", 0),
        ("alias", "link:../external", "../external", 0),
    ] {
        write_input(
            root,
            "package.json",
            json!({"dependencies":{name:specifier}}),
        );
        let lock = json!({"lockfileVersion":"9.0","importers":{
            ".":{"dependencies":{name:{"specifier":specifier,"version":format!("link:{target}")}}},
            "lib":{"publishDirectory":"dist"},"other":{}
        }});
        write_input(root, "pnpm-lock.yaml", &lock);
        let result = check_workspace(root, expected, (name, specifier, target));
        if expected == 1 {
            assert!(String::from_utf8_lossy(&result.stderr).contains(name));
        }
    }
}

#[test]
fn validate_allows_omitted_implicit_workspace_links_supported_by_pnpm() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join("lib")).unwrap();
    write_input(
        root,
        "lib/package.json",
        r#"{"name":"lib","version":"1.0.0"}"#,
    );
    for (pnpm, linking, name, spec, status) in [
        ("10.33.2", true, "lib", "^1", 1),
        ("11.28.10", true, "lib", "^1", 1),
        ("11.28.11", true, "lib", "^1", 0),
        ("11.28.11", true, "lib", "catalog:", 0),
        ("12.5.1", true, "lib", "^1", 1),
        ("12.6.0", true, "alias", "npm:lib@^1", 0),
        ("12.6.0", true, "lib", "catalog:", 1),
        ("12.18.0", true, "lib", "catalog:", 0),
        ("12.18.0", true, "lib", "^2", 1),
        ("12.18.0", true, "external", "^1", 1),
        ("12.18.0", true, "lib", "workspace:^1", 1),
        ("12.18.0", false, "lib", "^1", 1),
    ] {
        write_input(
            root,
            "package.json",
            json!({"packageManager":format!("pnpm@{pnpm}"),"dependencies":{name:spec}}),
        );
        write_input(
            root,
            "pnpm-workspace.yaml",
            format!(
                "packages: [lib]\npmOnFail: ignore\nexcludeLinksFromLockfile: true\nlinkWorkspacePackages: {linking}\ncatalog: {{lib: '^1'}}\n"
            ),
        );
        let lock = json!({"lockfileVersion":"9.0","settings":{"excludeLinksFromLockfile":true},"importers":{".":{},"lib":{}}});
        write_input(root, "pnpm-lock.yaml", &lock);
        check_workspace(root, status, (pnpm, name, spec));
    }
}

#[test]
fn validate_requires_a_local_resolution_for_workspace_dependencies() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_input(
        root,
        "pnpm-workspace.yaml",
        "packages: [app, lib]\ncatalog: {alias: 'workspace:lib@^1'}\n",
    );
    write_input(root, "package.json", "{}");
    fs::create_dir(root.join("app")).unwrap();
    fs::create_dir(root.join("lib")).unwrap();
    write_input(
        root,
        "lib/package.json",
        r#"{"name":"lib","version":"1.2.0"}"#,
    );
    let registry = ("1.2.0", "lib@1.2.0", None);
    let local = ("file:lib", "lib@file:lib", Some("lib"));
    let alias = ("lib@file:lib", "lib@file:lib", Some("lib"));
    let wrong_name = ("other@file:lib", "other@file:lib", Some("lib"));
    let wrong_target = ("file:app", "lib@file:app", Some("app"));
    let wrong_record = ("file:lib", "lib@file:lib", Some("app"));
    for (name, specifier, (pin, key, directory), expected) in [
        ("lib", "^1", registry, 0),
        ("lib", "workspace:^1", registry, 1),
        ("lib", "workspace:^1", local, 0),
        ("alias", "workspace:lib@^1", alias, 0),
        ("alias", "catalog:", alias, 0),
        ("alias", "workspace:../lib", alias, 0),
        ("lib", "workspace:^2", local, 1),
        ("alias", "workspace:lib@^1", wrong_name, 1),
        ("alias", "workspace:../lib", wrong_name, 1),
        ("lib", "workspace:^1", wrong_target, 1),
        ("lib", "workspace:^1", wrong_record, 1),
    ] {
        let meta = json!({name:{"injected":true}});
        write_input(
            root,
            "app/package.json",
            json!({"dependencies":{name:specifier},"dependenciesMeta":meta}),
        );
        let resolution = directory.map_or_else(
            || json!({"integrity":"sha512-abc"}),
            |path| json!({"type":"directory","directory":path}),
        );
        let mut lock = json!({"lockfileVersion":"9.0","importers":{".":{},"lib":{},"app":{
            "dependencies":{name:{"specifier":specifier,"version":pin}},"dependenciesMeta":meta
        }},"packages":{key:{"resolution":resolution}},"snapshots":{key:{}}});
        if specifier == "catalog:" {
            lock["catalogs"] =
                json!({"default":{"alias":{"specifier":"workspace:lib@^1","version":"file:lib"}}});
        }
        write_input(root, "pnpm-lock.yaml", &lock);
        check_workspace(root, expected, (name, specifier, pin));
    }
}

#[test]
fn validate_compares_unused_recorded_catalog_specifiers() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_input(root, "package.json", "{}");
    let lock = json!({"lockfileVersion":"9.0","importers":{".":{}},"catalogs":{
        "tools":{"foo":{"specifier":"^1","version":"1.2.0"}}
    }});
    write_input(root, "pnpm-lock.yaml", &lock);
    for (config, expected) in [
        ("catalogs: {tools: {foo: '^1', bar: '*'}}", 0),
        ("catalogs: {tools: {foo: '^1.1'}}", 1),
        ("catalog: {foo: '^1'}", 1),
    ] {
        write_input(
            root,
            "pnpm-workspace.yaml",
            format!("packages: []\n{config}\n"),
        );
        let result = check_workspace(root, expected, config);
        if expected == 1 {
            assert!(String::from_utf8_lossy(&result.stderr).contains("tools/foo"));
        }
    }
}

#[test]
fn validate_uses_the_recorded_manager_for_settings_and_hooks() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_input(root, "package.json", "{}");
    write_input(
        root,
        ".npmrc",
        "auto-install-peers=false\nignore-pnpmfile=true\n",
    );
    let project = json!({"lockfileVersion": "9.0", "importers": {".": {}}});
    write_input(
        root,
        "pnpm-lock.yaml",
        with_recorded_manager("11.28.12", &format!("{project}\n")),
    );
    check_workspace(root, 0, ());

    write_input(root, ".pnpmfile.mjs", "export const hooks = {}\n");
    let result = check_workspace(root, 1, ());
    assert!(String::from_utf8_lossy(&result.stderr).contains("pnpmfileChecksum differs"));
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

#[test]
fn validate_rejects_a_dedupe_peers_setting_mismatch() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_input(root, "package.json", "{}");
    write_input(
        root,
        "pnpm-workspace.yaml",
        "packages: []\ndedupePeers: true\n",
    );
    for (settings, status) in [
        ("", 1),
        ("settings: {dedupePeers: false}\n", 1),
        ("settings: {dedupePeers: true}\n", 0),
    ] {
        write_input(
            root,
            "pnpm-lock.yaml",
            format!("lockfileVersion: '9.0'\n{settings}importers: {{.: {{}}}}\n"),
        );
        check_workspace(root, status, settings);
    }
}

#[test]
fn validate_reads_pnpm9_peer_suffix_limit_from_npmrc() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_input(
        root,
        "package.json",
        json!({
            "packageManager": "pnpm@9.15.9",
            "pnpm": {"peersSuffixMaxLength": 32}
        }),
    );
    write_input(
        root,
        "pnpm-workspace.yaml",
        "packages: []\npeersSuffixMaxLength: 48\n",
    );
    let mut lock = json!({"lockfileVersion": "9.0", "importers": {".": {}}});
    write_input(root, "pnpm-lock.yaml", &lock);
    check_workspace(
        root,
        0,
        "pnpm 9 ignores the limit in package.json and workspace YAML",
    );

    write_input(
        root,
        ".npmrc",
        "peers-suffix-max-length=64 # peer suffix limit\n",
    );
    let result = check_workspace(root, 1, "missing the limit configured in .npmrc");
    assert!(String::from_utf8_lossy(&result.stderr).contains("peersSuffixMaxLength"));

    lock["settings"] = json!({"peersSuffixMaxLength": 64});
    write_input(root, "pnpm-lock.yaml", &lock);
    check_workspace(root, 0, "the lock records the .npmrc value");

    write_input(
        root,
        ".npmrc",
        "peers-suffix-max-length=\"72\" ; updated limit\n",
    );
    let result = check_workspace(root, 1, "the peer suffix limit changed");
    assert!(String::from_utf8_lossy(&result.stderr).contains("peersSuffixMaxLength"));

    lock["settings"]["peersSuffixMaxLength"] = json!(72);
    write_input(root, "pnpm-lock.yaml", &lock);
    check_workspace(root, 0, "the lock records the quoted .npmrc value");
}

#[test]
fn validate_reads_peer_suffix_limit_from_supported_sources() {
    for (version, limit) in [
        ("9.2.0", None),
        ("9.3.0", Some(64)),
        ("10.5.2", Some(64)),
        ("10.6.0", Some(48)),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_input(
            root,
            "package.json",
            json!({
                "packageManager": format!("pnpm@{version}"),
                "pnpm": {"peersSuffixMaxLength": 32}
            }),
        );
        let mut lock = json!({"lockfileVersion": "9.0", "importers": {".": {}}});
        write_input(root, "pnpm-lock.yaml", &lock);
        check_workspace(root, 0, version);

        write_input(root, ".npmrc", "peers-suffix-max-length=64\n");
        write_input(
            root,
            "pnpm-workspace.yaml",
            "packages: []\npeersSuffixMaxLength: 48\n",
        );
        let result = check_workspace(root, i32::from(limit.is_some()), version);
        if let Some(limit) = limit {
            assert!(String::from_utf8_lossy(&result.stderr).contains("peersSuffixMaxLength"));
            lock["settings"] = json!({"peersSuffixMaxLength": limit});
            write_input(root, "pnpm-lock.yaml", &lock);
            check_workspace(root, 0, version);
        }
    }
}

#[test]
fn validate_rejects_mismatched_recorded_resolution_settings() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut lock = json!({"lockfileVersion": "9.0", "importers": {".": {}}});
    for (version, field, default, configured) in [
        (
            "10.33.2",
            "injectWorkspacePackages",
            json!(false),
            json!(true),
        ),
        ("10.33.2", "peersSuffixMaxLength", json!(1000), json!(750)),
        ("12.15.0", "addMissingPeerTypes", json!(false), json!(true)),
    ] {
        write_input(
            root,
            "package.json",
            json!({"packageManager": format!("pnpm@{version}")}),
        );
        write_input(
            root,
            "pnpm-workspace.yaml",
            format!("packages: []\npmOnFail: ignore\n{field}: {configured}\n"),
        );
        for (value, status) in [
            (json!({}), 1),
            (json!({field: default}), 1),
            (json!({field: configured}), 0),
        ] {
            lock["settings"] = value;
            write_input(root, "pnpm-lock.yaml", &lock);
            let result = check_workspace(root, status, field);
            if status == 1 {
                assert!(String::from_utf8_lossy(&result.stderr).contains(field));
            }
        }
    }
}

#[test]
fn validate_compares_pnpm12_recorded_resolution_and_integrity_settings() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_input(
        root,
        "package.json",
        json!({"packageManager": "pnpm@12.15.0"}),
    );
    let workspace = "packages: []\npmOnFail: ignore\n";
    let enabled = "lockfile: {includeResolutionSettings: true, integrityTarget: tar}\n";
    let lock = json!({"lockfileVersion": "9.0", "importers": {".": {}}, "settings": {
        "autoDedupe": false,
        "dedupeInjectedDeps": true,
        "dedupePeerDependents": true,
        "linkWorkspacePackages": false,
        "integrityTarget": "tar"
    }});
    write_input(root, "pnpm-lock.yaml", &lock);
    write_input(root, "pnpm-workspace.yaml", format!("{workspace}{enabled}"));
    check_workspace(root, 0, "matching settings");

    for (field, configured) in [
        ("autoDedupe", "true"),
        ("dedupeInjectedDeps", "false"),
        ("dedupePeerDependents", "false"),
        ("linkWorkspacePackages", "deep"),
    ] {
        write_input(
            root,
            "pnpm-workspace.yaml",
            format!("{workspace}{enabled}{field}: {configured}\n"),
        );
        let result = check_workspace(root, 1, field);
        assert!(String::from_utf8_lossy(&result.stderr).contains(field));
    }
    write_input(
        root,
        "pnpm-workspace.yaml",
        format!("{workspace}lockfile: {{integrityTarget: tar}}\nautoDedupe: true\n"),
    );
    check_workspace(root, 0, "resolution settings are no longer checked");

    write_input(root, "pnpm-workspace.yaml", workspace);
    let result = check_workspace(root, 1, "changed integrity target");
    assert!(String::from_utf8_lossy(&result.stderr).contains("integrityTarget"));

    let mut unrecorded = lock;
    unrecorded["settings"] = json!({"integrityTarget": "tar"});
    write_input(root, "pnpm-lock.yaml", &unrecorded);
    write_input(root, "pnpm-workspace.yaml", format!("{workspace}{enabled}"));
    let result = check_workspace(root, 1, "enabled but absent settings");
    assert!(String::from_utf8_lossy(&result.stderr).contains("autoDedupe"));
}

#[test]
fn validate_detects_added_changed_and_removed_package_extensions() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_input(root, "package.json", r#"{"packageManager":"pnpm@10.33.2"}"#);
    // Generated by pnpm 10.33.2 for the extension below.
    let checksum = "sha256-gFzag6IRsulpdTRdkb1wLQgmLSEoJT1a56wBrteXILs=";
    let extension = "packageExtensions:\n  'unused-probe@*':\n    dependencies: {dummy: '1.0.0'}\n";
    let changed = extension.replace("1.0.0", "2.0.0");
    for (recorded, configured, status) in [
        (Some(checksum), extension, 0),
        (None, extension, 1),
        (Some(checksum), changed.as_str(), 1),
        (Some(checksum), "", 1),
        (None, "packageExtensions: {}\n", 0),
        (None, "packageExtensions: null\n", 0),
        (Some(checksum), "packageExtensions: null\n", 1),
    ] {
        let mut lock = json!({"lockfileVersion": "9.0", "importers": {".": {}}});
        if let Some(recorded) = recorded {
            lock["packageExtensionsChecksum"] = json!(recorded);
        }
        write_input(root, "pnpm-lock.yaml", &lock);
        write_input(
            root,
            "pnpm-workspace.yaml",
            format!("packages: []\n{configured}"),
        );
        let result = check_workspace(root, status, ());
        if status == 1 {
            assert!(String::from_utf8_lossy(&result.stderr).contains("packageExtensionsChecksum"));
        }
    }
}

#[test]
fn validate_compares_patch_declarations_and_contents() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let contents = "diff --git a/index.js b/index.js\n--- a/index.js\n+++ b/index.js\n@@ -1 +1 @@\n-old\n+new\n";
    // Recorded by pnpm 10.33.2 and 12.15.0 for the patch above.
    let hash = "39d1d17e986e1d5203cab3cb5cf582396a95b3b12c3d7ae535677c53afca149c";
    for (manifest, record) in [
        (
            json!({"packageManager":"pnpm@10.33.2"}),
            json!({"hash":hash,"path":"probe.patch"}),
        ),
        (json!({}), json!(hash)),
    ] {
        let lock = json!({"lockfileVersion":"9.0","importers":{".":{}},"patchedDependencies":{"unused@1.0.0":record}});
        write_input(root, "package.json", &manifest);
        write_input(root, "pnpm-lock.yaml", &lock);
        write_input(root, "probe.patch", contents);
        write_input(
            root,
            "pnpm-workspace.yaml",
            "packages: []\npatchedDependencies: {'unused@1.0.0': ./probe.patch}\n",
        );
        check_workspace(root, 0, ());

        write_input(root, "probe.patch", contents.replace("+new", "+edited"));
        let result = check_workspace(root, 1, ());
        assert!(String::from_utf8_lossy(&result.stderr).contains("patchedDependencies"));

        write_input(root, "pnpm-workspace.yaml", "packages: []\n");
        let result = check_workspace(root, 1, ());
        assert!(String::from_utf8_lossy(&result.stderr).contains("patchedDependencies"));
    }
}

#[test]
fn validate_filters_ignored_optional_declarations_before_selecting_the_dependency_group() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let pin = json!({"specifier":"^1","version":"1.0.0"});
    let optional = json!({"optionalDependencies":{"foo":"^1"}});
    let peer = json!({"optionalDependencies":{"foo":"*"},"peerDependencies":{"foo":"^1"}});
    let dev = json!({"optionalDependencies":{"foo":"*"},"devDependencies":{"foo":"^1"}});
    let both = json!({"optionalDependencies":{"foo":"^1"},"dependencies":{"foo":"*"}});
    let prod_group = Some("dependencies");
    let opt_group = Some("optionalDependencies");
    for (manager, manifest, rules, group, status) in [
        ("10.28.1", &optional, vec!["foo"], None, 0),
        ("10.28.1", &both, vec!["f*"], None, 0),
        ("10.28.1", &dev, vec!["foo"], Some("devDependencies"), 0),
        ("10.28.1", &peer, vec!["foo"], prod_group, 0),
        ("12.15.0", &peer, vec!["foo"], prod_group, 1),
        ("12.15.0", &peer, vec!["foo"], None, 0),
        ("10.28.1", &optional, vec!["f*", "!foo"], opt_group, 0),
        ("11.21.0", &optional, vec!["f*", "!foo"], opt_group, 1),
        ("10.28.1", &optional, vec!["!foo", "f*"], None, 0),
        (
            "10.28.1",
            &json!({"dependencies":{"foo":"^1"}}),
            vec!["foo"],
            None,
            1,
        ),
        ("10.28.1", &optional, vec!["bar"], None, 1),
        ("10.28.1", &optional, vec!["foo"], opt_group, 1),
    ] {
        let mut manifest = manifest.clone();
        manifest["packageManager"] = json!(format!("pnpm@{manager}"));
        write_input(root, "package.json", &manifest);
        write_input(
            root,
            "pnpm-workspace.yaml",
            json!({"packages":[], "pmOnFail":"ignore", "ignoredOptionalDependencies":rules}),
        );
        let mut recorded = rules.clone();
        recorded.sort_unstable();
        let mut lock = json!({"lockfileVersion":"9.0","ignoredOptionalDependencies":recorded,"importers":{".":{}}});
        if let Some(group) = group {
            lock["importers"]["."][group] = json!({"foo":pin});
            lock["packages"] = json!({"foo@1.0.0":{"resolution":{}}});
            lock["snapshots"] = json!({"foo@1.0.0":{}});
        }
        write_input(root, "pnpm-lock.yaml", &lock);
        check_workspace(root, status, (&manifest, &rules));
    }
}

#[cfg(unix)]
#[test]
fn validate_follows_workspace_directory_links_and_preserves_importer_paths() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("ws");
    let external = dir.path().join("external");
    fs::create_dir_all(external.join("nested")).unwrap();
    fs::create_dir_all(root.join("packages/internal")).unwrap();
    for path in [external.join("nested"), root.join("packages/internal")] {
        fs::write(
            path.join("package.json"),
            r#"{"name":"lib","version":"1.0.0"}"#,
        )
        .unwrap();
    }
    symlink(&external, root.join("linked")).unwrap();
    symlink("packages/internal", root.join("alias")).unwrap();
    symlink(&root, external.join("back")).unwrap();
    let nested = "linked/nested";
    let dirs = &["linked/**"][..];
    let aliases = &["alias", "packages/*"][..];
    for (manager, globs, member, spec, has_importer, status) in [
        ("10.28.1", dirs, nested, "workspace:^1", false, 0),
        ("10.28.1", dirs, nested, "workspace:^2", false, 1),
        ("10.28.1", aliases, "alias", "workspace:^1", true, 0),
        ("10.28.1", &["alias"], "alias", "workspace:^1", false, 1),
        ("12.7.0", dirs, nested, "workspace:^1", false, 1),
        ("12.8.0", dirs, nested, "workspace:^1", false, 0),
        ("12.14.0", dirs, nested, "workspace:^1", true, 0),
        ("12.15.0", dirs, nested, "workspace:^1", true, 1),
        (
            "12.15.0",
            dirs,
            nested,
            "workspace:./linked/nested",
            true,
            0,
        ),
    ] {
        write_input(
            &root,
            "package.json",
            json!({"packageManager":format!("pnpm@{manager}"),"dependencies":{"lib":spec}}),
        );
        write_input(
            &root,
            "pnpm-workspace.yaml",
            json!({"packages":globs,"pmOnFail":"ignore"}),
        );
        let mut lock = json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{"lib":{"specifier":spec,"version":format!("link:{member}")}}}}});
        if has_importer {
            lock["importers"][member] = json!({});
        }
        if globs.contains(&"packages/*") {
            lock["importers"]["packages/internal"] = json!({});
        }
        write_input(&root, "pnpm-lock.yaml", &lock);
        check_workspace(&root, status, (manager, member, spec));
        if manager == "12.15.0" && spec == "workspace:^1" {
            let allowed = Command::new(CLI)
                .current_dir(&root)
                .args(["--workspace-root", "..", "validate", "--workspace"])
                .output()
                .unwrap();
            assert!(allowed.status.success(), "{}", report(&allowed));
        }
    }
    write_input(
        &root,
        "package.json",
        json!({"packageManager":"pnpm@12.19.0","dependencies":{"lib":"^1"}}),
    );
    write_input(
        &root,
        "pnpm-workspace.yaml",
        "packages: ['linked/*']\npmOnFail: ignore\nlinkWorkspacePackages: true\nexcludeLinksFromLockfile: true",
    );
    write_input(
        &root,
        "pnpm-lock.yaml",
        json!({"lockfileVersion":"9.0","settings":{"excludeLinksFromLockfile":true},"importers":{".":{},"linked/nested":{}}}),
    );
    check_workspace(&root, 0, "excluded implicit workspace link");
    write_input(&root, "pnpm-workspace.yaml", "packages: ['linked/*']");
    fs::write(
        external.join("nested/package.json"),
        r#"{"name":"lib","version":"1.0.0","dependencies":{"child":"link:./child"}}"#,
    )
    .unwrap();
    write_input(
        &root,
        "package.json",
        r#"{"packageManager":"pnpm@10.28.1"}"#,
    );
    write_input(
        &root,
        "pnpm-lock.yaml",
        r#"{"lockfileVersion":"9.0","importers":{".":{}}}"#,
    );
    assert!(report(&check_workspace(&root, 1, ())).contains("child"));
}

#[test]
fn legacy_pnpm_keeps_workspace_members_when_dev_engines_names_npm() {
    let repo = Repo::new();
    repo.write("pnpm-workspace.yaml", "{}\n");
    for version in ["9.15.9", "10.4.1"] {
        let manifest = json!({"packageManager":format!("pnpm@{version}"),
            "devEngines":{"packageManager":{"name":"npm","version":"^11"}}});
        repo.write("package.json", &manifest.to_string());
        repo.commit("record a legacy pnpm workspace with npm engine metadata");
        check_workspace(repo.0.path(), 0, version);
        let repaired = repo.cmd(CLI, &["repair", "HEAD"]);
        assert!(repaired.status.success(), "{}", report(&repaired));
        assert!(
            graph(&repaired.stdout)["importers"]
                .get("apps/web")
                .is_some()
        );
    }
}

#[test]
fn a_locked_modern_manager_uses_dev_engines_over_a_legacy_pin() {
    let repo = Repo::new();
    repo.write("package.json", r#"{"packageManager":"pnpm@9.15.9","devEngines":{"packageManager":{"name":"pnpm","version":"^12.20.0"}}}"#);
    let project = repo.git(&["show", "HEAD:pnpm-lock.yaml"]);
    let input = with_recorded_manager("12.21.0", &project);
    repo.write("pnpm-workspace.yaml", "packages: ['apps/*']\n");
    repo.write("pnpm-lock.yaml", &input);
    repo.commit("record the package manager selected by devEngines");
    check_workspace(repo.0.path(), 0, "modern bootstrap");
    let out = repo.cmd(CLI, &["converge", "HEAD"]);
    assert!(out.status.success(), "{}", report(&out));
    assert_eq!(out.stdout, input.as_bytes());
    let manifest: Value = serde_json::from_str(&repo.git(&["show", "HEAD:package.json"])).unwrap();
    let member: Value =
        serde_json::from_str(&repo.git(&["show", "HEAD:apps/web/package.json"])).unwrap();
    for config in [json!({}), json!({"packageManager":"pnpm@12.21.0"})] {
        let context = json!({"target":"ours","manifests":{".":manifest,"apps/web":member},
            "configurations":[{},{},{}],"configuration":config,"patches":{}});
        repo.write("ctx.json", &context.to_string());
        let out = repo.cmd(
            CLI,
            &[
                "merge",
                "pnpm-lock.yaml",
                "pnpm-lock.yaml",
                "pnpm-lock.yaml",
                "--context",
                "ctx.json",
            ],
        );
        assert!(out.status.success(), "{}", report(&out));
        assert_eq!(graph(&out.stdout), graph(project.as_bytes()));
        let merged = Lockfile::parse(std::str::from_utf8(&out.stdout).unwrap()).unwrap();
        assert_eq!(
            merged.recorded_pnpm_version().unwrap().to_string(),
            "12.21.0"
        );
    }
}

#[cfg(unix)]
#[test]
fn parallel_workspace_validation_reports_the_first_error_without_waiting_on_a_fifo() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_input(root, "package.json", "{}");
    write_input(root, "pnpm-workspace.yaml", "packages: ['apps/*']");
    write_input(
        root,
        "pnpm-lock.yaml",
        "lockfileVersion: '9.0'\nimporters: {.: {}}\n",
    );
    for index in 0..31 {
        let manifest = if index == 0 { "{invalid" } else { "{}" };
        write_input(root, &format!("apps/{index:02}/package.json"), manifest);
    }
    fs::create_dir(root.join("apps/31")).unwrap();
    let fifo = Command::new("mkfifo")
        .arg(root.join("apps/31/package.json"))
        .output()
        .unwrap();
    assert!(fifo.status.success(), "{}", report(&fifo));

    let out = output_with_timeout(
        Command::new(CLI)
            .current_dir(root)
            .args(["validate", "--workspace"]),
    );
    assert_eq!(out.status.code(), Some(2), "{}", report(&out));
    assert!(
        report(&out).contains("apps/00/package.json"),
        "{}",
        report(&out)
    );
}

#[test]
fn workspace_commands_share_the_environment_manager_policy() {
    let repo = Repo::new();
    let manifest = json!({"packageManager":"pnpm@12.21.0"});
    repo.write("package.json", &manifest.to_string());
    repo.write(
        "pnpm-lock.yaml",
        "lockfileVersion: '9.0'\nimporters: {.: {}}\n",
    );
    for (workspace, settings, policies) in [
        (
            "packages: []\n",
            json!({}),
            [None, Some(("pnpm_config_pm_on_fail", "ignore"))],
        ),
        (
            "packages: []\npmOnFail: ignore\n",
            json!({"pmOnFail":"ignore"}),
            [Some(("PNPM_CONFIG_PM_ON_FAIL", "download")), None],
        ),
    ] {
        repo.write("pnpm-workspace.yaml", workspace);
        repo.write(
            "context.json",
            &json!({"target":"ours","manifests":{".":manifest},
                "configuration":settings,"configurations":[{},{},{}],"patches":{}
            })
            .to_string(),
        );
        repo.commit("record the manager policy");
        for (policy, required_pin) in policies.into_iter().zip([true, false]) {
            for args in [
                &["validate", "--workspace"][..],
                &["repair", "HEAD"],
                &["converge", "HEAD"],
                &[
                    "merge",
                    "pnpm-lock.yaml",
                    "pnpm-lock.yaml",
                    "pnpm-lock.yaml",
                    "--context",
                    "context.json",
                ],
            ] {
                let mut command = registry_command(repo.0.path());
                if let Some((name, value)) = policy {
                    command.env(name, value);
                }
                let out = command.args(args).output().unwrap();
                assert_eq!(
                    out.status.success(),
                    !required_pin,
                    "{args:?}: {}",
                    report(&out)
                );
                if required_pin {
                    assert!(
                        report(&out).contains("packageManagerDependencies"),
                        "{}",
                        report(&out)
                    );
                }
            }
        }
    }
}

#[test]
fn git_merge_driver_obeys_the_invocations_environment_manager_policy() {
    let repo = Repo::new();
    repo.write("package.json", r#"{"packageManager":"pnpm@12.21.0"}"#);
    repo.write("pnpm-workspace.yaml", "packages: ['apps/*']\n");
    repo.commit("declare a manager without a bootstrap record");
    repo.git(&["branch", "-f", "topic", "HEAD"]);
    repo.branches(|_, _| {});
    let merge = || {
        let mut command = Command::new("git");
        command
            .current_dir(repo.0.path())
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("pnpm_config_pm_on_fail")
            .env_remove("PNPM_CONFIG_PM_ON_FAIL")
            .args(["merge", "--no-commit", "--no-edit", "topic"]);
        command
    };
    let out = merge().output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", report(&out));
    assert!(
        report(&out).contains("packageManagerDependencies"),
        "{}",
        report(&out)
    );
    repo.git(&["merge", "--abort"]);
    let out = merge()
        .env("pnpm_config_pm_on_fail", "ignore")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", report(&out));
    assert_both(graph(repo.git(&["show", ":pnpm-lock.yaml"]).as_bytes()));
}

#[test]
fn validate_discovers_only_the_members_selected_by_the_pnpm_version_and_globs() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("app");
    for path in [root.join("internal"), dir.path().join("shared")] {
        fs::create_dir_all(&path).unwrap();
        fs::write(
            path.join("package.json"),
            r#"{"name":"lib","version":"1.0.0"}"#,
        )
        .unwrap();
    }
    for (version, yaml, members, code) in [
        ("", "{}", vec![], 0),
        ("", "packages: ['internal']", vec!["internal"], 0),
        ("9.15.9", "{}", vec!["internal"], 0),
        ("10.4.1", "{}", vec!["internal"], 0),
        ("10.4.1", "linkWorkspacePackages: true", vec![], 2),
        ("10.5.0", "{}", vec![], 0),
        ("12.18.0", "linkWorkspacePackages: true", vec![], 0),
        ("12.18.0", "packages: ['**']", vec!["internal"], 0),
        ("12.18.0", "packages: ['../shared']", vec!["../shared"], 0),
        ("12.18.0", "packages: ['../*']", vec!["../shared"], 0),
        ("12.18.0", "packages: ['../sha*']", vec![], 1),
    ] {
        let mut manifest = json!({"pnpm":{"packages":["unused"]}});
        if !version.is_empty() {
            manifest["packageManager"] = json!(format!("pnpm@{version}"));
        }
        let mut lock = json!({"lockfileVersion":"9.0","importers":{".":{}}});
        for &id in &members {
            lock["importers"][id] = json!({});
        }
        if members.contains(&"../shared") {
            manifest["dependencies"] = json!({"lib":"workspace:*"});
            lock["importers"]["."]["dependencies"] =
                json!({"lib":{"specifier":"workspace:*","version":"link:../shared"}});
        }
        write_input(&root, "package.json", &manifest);
        write_input(&root, "pnpm-workspace.yaml", yaml);
        let project = lock.to_string();
        let lock = if version.starts_with("12.") {
            with_recorded_manager(version, &project)
        } else {
            project
        };
        write_input(&root, "pnpm-lock.yaml", lock);
        if yaml.contains("../") {
            let out = check_workspace(&root, 2, (version, yaml));
            assert!(report(&out).contains("workspace glob escapes the root"));
            let allowed = Command::new(CLI)
                .current_dir(&root)
                .args(["--workspace-root", "..", "validate", "--workspace"])
                .output()
                .unwrap();
            assert_eq!(allowed.status.code(), Some(code), "{}", report(&allowed));
        } else {
            check_workspace(&root, code, (version, yaml));
        }
    }
}

#[cfg(unix)]
#[test]
fn validate_resolves_only_symlinks_selected_by_a_workspace_pattern() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_input(root, "package.json", "{}");
    write_input(
        root,
        "pnpm-lock.yaml",
        "lockfileVersion: '9.0'\nimporters: {.: {}}\n",
    );
    std::os::unix::fs::symlink("scratch", root.join("scratch")).unwrap();
    for (pattern, code) in [
        ("app", 0),
        ("'*', '!scratch'", 0),
        ("'**', '!scratch/**'", 0),
        ("scratch", 0),
    ] {
        write_input(
            root,
            "pnpm-workspace.yaml",
            format!("packages: [{pattern}]"),
        );
        check_workspace(root, code, ());
    }
}

#[test]
fn validate_checks_recorded_range_links_for_the_releases_that_verify_them() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join("lib")).unwrap();
    for (version, enabled, spec, target_version, code) in [
        ("12.18.0", true, "^1", "2.0.0", 0),
        ("12.19.0", true, "^1", "2.0.0", 1),
        ("12.19.0", true, "^1", "1.1.0", 0),
        ("12.19.0", true, "npm:lib@^1", "2.0.0", 1),
        ("12.19.0", true, "npm:^1", "1.1.0", 0),
        ("11.28.12", true, "npm:^1", "2.0.0", 1),
        ("12.19.0", false, "^1", "2.0.0", 0),
        ("12.19.0", true, "link:lib", "2.0.0", 0),
        ("11.27.1", true, "^1", "2.0.0", 0),
        ("11.28.0", true, "^1", "2.0.0", 1),
    ] {
        write_input(
            root,
            "lib/package.json",
            json!({"name":"lib","version":target_version}),
        );
        write_input(
            root,
            "package.json",
            json!({"packageManager":format!("pnpm@{version}"),"dependencies":{"lib":spec}}),
        );
        for members in ["lib", ""] {
            write_input(
                root,
                "pnpm-workspace.yaml",
                format!(
                    "packages: [{members}]\npmOnFail: ignore\nlinkWorkspacePackages: {enabled}\n"
                ),
            );
            let mut lock = json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{"lib":{"specifier":spec,"version":"link:lib"}}}}});
            if !members.is_empty() {
                lock["importers"][members] = json!({});
            }
            write_input(root, "pnpm-lock.yaml", &lock);
            check_workspace(root, code, (version, spec, members));
        }
    }
}

#[test]
fn validate_compares_ignored_optional_dependencies_as_an_unordered_list() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_input(root, "package.json", "{}");
    for (recorded, configured, status) in [
        ("", "[]", 0),
        ("", "[fsevents]", 1),
        (
            "ignoredOptionalDependencies: [fsevents, canvas]\n",
            "[canvas, fsevents]",
            0,
        ),
        ("ignoredOptionalDependencies: [fsevents]\n", "[]", 1),
    ] {
        write_input(
            root,
            "pnpm-lock.yaml",
            format!("lockfileVersion: '9.0'\n{recorded}importers: {{.: {{}}}}\n"),
        );
        write_input(
            root,
            "pnpm-workspace.yaml",
            format!("packages: []\nignoredOptionalDependencies: {configured}\n"),
        );
        let result = check_workspace(root, status, ());
        if status == 1 {
            assert!(
                String::from_utf8_lossy(&result.stderr).contains("ignoredOptionalDependencies")
            );
        }
    }
}

#[test]
fn validate_rejects_reordered_overrides() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_input(root, "package.json", "{}");
    let rules = [
        "  'foo@^1.0.0': '2.0.0'\n",
        "  'foo@>=1.0.0 <2.0.0': '3.0.0'\n",
    ];
    write_input(
        root,
        "pnpm-lock.yaml",
        format!(
            "lockfileVersion: '9.0'\nimporters: {{.: {{}}}}\noverrides:\n{}{}",
            rules[0], rules[1]
        ),
    );
    for (first, second, status) in [(rules[0], rules[1], 0), (rules[1], rules[0], 1)] {
        write_input(
            root,
            "pnpm-workspace.yaml",
            format!("packages: []\noverrides:\n{first}{second}"),
        );
        let result = check_workspace(root, status, ());
        if status == 1 {
            assert!(String::from_utf8_lossy(&result.stderr).contains("overrides differ"));
        }
    }
}

fn write_input(root: &Path, name: &str, contents: impl std::fmt::Display) {
    let path = root.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents.to_string()).unwrap();
}

#[test]
fn converge_tracks_an_installed_git_ignored_member_from_addition_to_removal() {
    let r = Repo::new();
    r.write(
        "package.json",
        r#"{"private":true,"packageManager":"pnpm@12.21.0"}"#,
    );
    r.write(".gitignore", "apps/generated/\n");
    r.commit("ignore generated files");
    let mut manifest = json!({"dependencies":{"local":"link:../local"},
        "dependenciesMeta":{"local":{"injected":false}},
        "publishConfig":{"directory":"dist","linkDirectory":false}});
    r.write("apps/generated/package.json", &manifest.to_string());
    let mut candidate = graph(&fs::read(r.0.path().join("pnpm-lock.yaml")).unwrap());
    candidate["importers"]["apps/generated"] = json!({"dependencies":{"local":{"specifier":"link:../local","version":"link:../local"}},
            "dependenciesMeta":manifest["dependenciesMeta"],"publishDirectory":"dist","linkDirectory":false});
    r.write("pnpm-lock.yaml", &candidate.to_string());
    check_workspace(r.0.path(), 0, "installed candidate");
    let result = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(result.status.success(), "{}", report(&result));
    r.write(
        "pnpm-lock.yaml",
        std::str::from_utf8(&result.stdout).unwrap(),
    );
    check_workspace(r.0.path(), 0, "converged output");
    r.commit("record the generated importer");
    let repeat = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(repeat.status.success(), "{}", report(&repeat));
    assert_eq!(repeat.stdout, result.stdout);
    let new_link = "link:../other";
    manifest["dependencies"]["local"] = json!(new_link);
    manifest["publishConfig"] = json!({"directory":"build"});
    r.write("apps/generated/package.json", &manifest.to_string());
    candidate["importers"]["apps/generated"]["publishDirectory"] = json!("build");
    candidate["importers"]["apps/generated"]
        .as_object_mut()
        .unwrap()
        .remove("linkDirectory");
    candidate["importers"]["apps/generated"]["dependencies"]["local"] =
        json!({"specifier":new_link,"version":new_link});
    r.write("pnpm-lock.yaml", &candidate.to_string());
    let edit = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(edit.status.success(), "{}", report(&edit));
    r.write("pnpm-lock.yaml", std::str::from_utf8(&edit.stdout).unwrap());
    check_workspace(r.0.path(), 0, "edited generated member");
    r.commit("update generated member");
    fs::remove_dir_all(r.0.path().join("apps/generated")).unwrap();
    candidate["importers"]
        .as_object_mut()
        .unwrap()
        .remove("apps/generated");
    r.write("pnpm-lock.yaml", &candidate.to_string());
    let removed = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(removed.status.success(), "{}", report(&removed));
    r.write(
        "pnpm-lock.yaml",
        std::str::from_utf8(&removed.stdout).unwrap(),
    );
    check_workspace(r.0.path(), 0, "removed generated member");
}

#[test]
fn parent_relative_convergence_uses_git_visibility_and_recorded_ignored_members() {
    let r = Repo::new();
    let root = r.0.path().join("ws");
    r.write(".gitignore", "/ws/apps/generated/\n/ws/apps/ignored/\n");
    r.write("ws/package.json", r#"{"packageManager":"pnpm@12.15.0"}"#);
    r.write("ws/apps/tracked/package.json", "{}");
    r.write("ws/apps/generated/package.json", "{}");
    r.write(
        "ws/apps/ignored/package.json",
        r#"{"dependencies":{"missing":"1.0.0"}}"#,
    );
    let lock = json!({"lockfileVersion":"9.0","importers":{".":{},"apps/tracked":{}, "apps/generated":{}}});
    r.write("ws/pnpm-lock.yaml", &lock.to_string());
    for pattern in ["apps/*", "../ws/apps/*"] {
        r.write(
            "ws/pnpm-workspace.yaml",
            &format!("packages: ['{pattern}']\npmOnFail: ignore\n"),
        );
        r.commit("record workspace glob");
        let out = Command::new(CLI)
            .current_dir(&root)
            .args(["--workspace-root", "..", "converge", "HEAD"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{pattern}: {}", report(&out));
        assert_eq!(
            graph(&out.stdout)["importers"],
            lock["importers"],
            "{pattern}"
        );
    }
}

#[test]
fn generated_baseline_uses_the_effective_workspace_metadata_once() {
    let repo = Repo::new();
    let hook = "exports.hooks={readPackage(p){if(p.name==='generated'){if(p.devEngines)throw Error('ran twice');p.devEngines={runtime:{name:'node',version:'22'}}}return p}}";
    repo.write(".gitignore", "apps/generated/\n");
    repo.write(".pnpmfile.cjs", hook);
    repo.write("apps/generated/package.json", r#"{"name":"generated"}"#);
    let mut lock = graph(&fs::read(repo.0.path().join("pnpm-lock.yaml")).unwrap());
    lock["pnpmfileChecksum"] = json!(sha256_hook(hook));
    lock["importers"]["apps/generated"] = json!({});
    repo.write("pnpm-lock.yaml", &lock.to_string());
    repo.commit("record ignored member and its effective importer");
    let out = repo.cmd(CLI, &["converge", "HEAD"]);
    assert!(out.status.success(), "{}", report(&out));
    assert_eq!(graph(&out.stdout), lock);
}

#[test]
fn converge_uses_recorded_specifiers_once_for_generated_members() {
    let r = Repo::new();
    r.write(".gitignore", "apps/generated/\n");
    let overrides = json!({"is-number@5.0.0":"6.0.0","is-number@6.0.0":"7.0.0"});
    r.write(
        "pnpm-workspace.yaml",
        &json!({"packages":["apps/*"],"overrides":overrides}).to_string(),
    );
    let id = "apps/generated";
    let path = "apps/generated/package.json";
    let mut lock = graph(&fs::read(r.0.path().join("pnpm-lock.yaml")).unwrap());
    lock["overrides"] = overrides.clone();
    let importer = |version: &str| json!({"dependencies":{"is-number":{"specifier":version,"version":version}}});
    let manifest = |version: &str| json!({"dependencies":{"is-number":version}}).to_string();
    r.write(path, &manifest("5.0.0"));
    lock["importers"][id] = importer("6.0.0");
    lock["packages"]["is-number@6.0.0"] = json!({"resolution":{}});
    lock["snapshots"]["is-number@6.0.0"] = json!({});
    r.write("pnpm-lock.yaml", &lock.to_string());
    check_workspace(r.0.path(), 0, "baseline");
    r.commit("record the overridden importer");

    r.write(path, &manifest("6.0.0"));
    let stale = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(!stale.status.success(), "{}", report(&stale));
    lock["importers"][id] = importer("7.0.0");
    lock["packages"]["is-number@7.0.0"] = json!({"resolution":{}});
    lock["snapshots"]["is-number@7.0.0"] = json!({});
    r.write("pnpm-lock.yaml", &lock.to_string());
    let edit = r.cmd(CLI, &["converge", "HEAD"]);

    fs::remove_file(r.0.path().join(path)).unwrap();
    lock["importers"].as_object_mut().unwrap().remove(id);
    r.write("pnpm-lock.yaml", &lock.to_string());
    let remove = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(
        edit.status.success() && remove.status.success(),
        "edit: {}\nremove: {}",
        report(&edit),
        report(&remove)
    );
    assert_eq!(graph(&edit.stdout)["importers"][id], importer("7.0.0"));
    assert!(graph(&remove.stdout)["importers"].get(id).is_none());

    // A rule and an authored specifier can change while the locked importer stays identical.
    r.write(path, &manifest("6.0.0"));
    lock["importers"][id] = importer("6.0.0");
    lock["overrides"] = json!({"is-number@5.0.0":"6.0.0"});
    r.write(
        "pnpm-workspace.yaml",
        &json!({"packages":["apps/*"],"overrides":lock["overrides"]}).to_string(),
    );
    r.write("pnpm-lock.yaml", &lock.to_string());
    let unchanged = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(unchanged.status.success(), "{}", report(&unchanged));
    assert_eq!(graph(&unchanged.stdout)["importers"][id], importer("6.0.0"));

    // The new extension affects only the release the manifest just stopped using.
    lock["overrides"] = overrides;
    let settings = json!({"packages":["apps/*"],"overrides":lock["overrides"],
        "packageExtensions":{"is-number@6":{"dependencies":{"is-buffer":"2.0.5"}}}});
    r.write("pnpm-workspace.yaml", &settings.to_string());
    // Recorded by pnpm 10.34.9 for the extension above.
    lock["packageExtensionsChecksum"] =
        json!("sha256-zWdDqa44lCRfRipKQcYOcX1RGy6x468mGsfynbmxO5k=");
    lock["importers"][id] = importer("7.0.0");
    for section in ["packages", "snapshots"] {
        lock[section]
            .as_object_mut()
            .unwrap()
            .remove("is-number@6.0.0");
    }
    r.write("pnpm-lock.yaml", &lock.to_string());
    let replaced = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(replaced.status.success(), "{}", report(&replaced));
    assert_eq!(graph(&replaced.stdout)["importers"][id], importer("7.0.0"));
}

#[test]
fn converge_keeps_a_generated_members_peer_pin_across_an_unrelated_edit() {
    let r = Repo::new();
    r.write(".gitignore", "apps/generated/\n");
    let id = "apps/generated";
    let mut lock = graph(&fs::read(r.0.path().join("pnpm-lock.yaml")).unwrap());
    for (range, pin, link, expected) in [
        ("^1", "1.0.0", "link:../before", "1.0.0"),
        ("^1", "1.1.0", "link:../after", "1.0.0"),
        (">=1", "1.1.0", "link:../after", "1.1.0"),
    ] {
        r.write(
            "apps/generated/package.json",
            &json!({"peerDependencies":{"foo":range},"dependencies":{"local":link}}).to_string(),
        );
        lock["importers"][id] = json!({"dependencies":{"foo":{"specifier":range,"version":pin},"local":{"specifier":link,"version":link}}});
        let key = format!("foo@{pin}");
        lock["packages"][&key] = json!({"resolution":{}});
        lock["snapshots"][&key] = json!({});
        r.write("pnpm-lock.yaml", &lock.to_string());
        if pin == "1.0.0" {
            r.commit("record the generated member's peer");
            continue;
        }
        let result = r.cmd(CLI, &["converge", "HEAD"]);
        assert!(result.status.success(), "{}", report(&result));
        let doc = graph(&result.stdout);
        assert_eq!(
            doc["importers"][id]["dependencies"]["foo"]["version"], expected,
            "{range}"
        );
        assert_eq!(
            doc["importers"][id]["dependencies"]["local"]["version"],
            link
        );
    }
}

#[test]
fn converge_accepts_an_ignored_members_dependency_edit_with_unchanged_dev_engines() {
    let r = Repo::new();
    r.write(".gitignore", "apps/generated/\n");
    let mut lock = graph(&fs::read(r.0.path().join("pnpm-lock.yaml")).unwrap());
    let mut member = json!({"devEngines":{"packageManager":{"name":"pnpm","version":"10.34.9"}}});
    for spec in ["link:../original", "link:../edited"] {
        member["dependencies"]["local"] = json!(spec);
        lock["importers"]["apps/generated"]["dependencies"]["local"] =
            json!({"specifier":spec,"version":spec});
        r.write("apps/generated/package.json", &member.to_string());
        r.write("pnpm-lock.yaml", &lock.to_string());
        if spec == "link:../original" {
            r.commit("record generated importer");
        }
    }
    let output = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(output.status.success(), "{}", report(&output));
    assert_eq!(
        graph(&output.stdout)["importers"]["apps/generated"],
        lock["importers"]["apps/generated"]
    );
}

#[test]
fn converge_ignores_changes_to_inactive_package_json_settings() {
    let r = Repo::new();
    let mut root = json!({"packageManager":"pnpm@12.21.0"});
    r.write("package.json", &root.to_string());
    r.commit("use pnpm 12");
    root["pnpm"] = json!({"ignoredBuiltDependencies":["build-tool"]});
    r.write("package.json", &root.to_string());
    let result = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(result.status.success(), "{}", report(&result));
    assert_eq!(
        result.stdout,
        fs::read(r.0.path().join("pnpm-lock.yaml")).unwrap()
    );
}

#[test]
fn convergence_uses_the_bootstrap_version_for_unpinned_workspace_configuration() {
    let r = Repo::new();
    let raw = fs::read_to_string(r.0.path().join("pnpm-lock.yaml")).unwrap();
    let input = with_recorded_manager("12.21.0", &raw);
    r.write("pnpm-lock.yaml", &input);
    r.write("package.json", r#"{"pnpm":"unused by this version"}"#);
    r.commit("lock the package manager");
    check_workspace(r.0.path(), 0, "bootstrap version");
    let out = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(out.status.success(), "{}", report(&out));
    assert_eq!(out.stdout, input.as_bytes());
}

#[test]
fn workspace_commands_preserve_an_ignored_optional_dependency_even_when_another_member_uses_it() {
    let r = Repo::new();
    let root = json!({"packageManager":"pnpm@10.34.9","optionalDependencies":{"shared":"1.0.0"}});
    let member = json!({"dependencies":{"shared":"1.0.0"}});
    let settings = json!({"packages":["apps/*"],"ignoredOptionalDependencies":["shared"]});
    let lock = json!({"lockfileVersion":"9.0","ignoredOptionalDependencies":["shared"],
        "importers":{".":{},"apps/web":{"dependencies":{"shared":{"specifier":"1.0.0","version":"1.0.0"}}}},
        "packages":{"shared@1.0.0":{"resolution":{}}},"snapshots":{"shared@1.0.0":{}}}).to_string();
    r.write("package.json", &root.to_string());
    r.write("apps/web/package.json", &member.to_string());
    r.write("pnpm-workspace.yaml", &settings.to_string());
    r.write("pnpm-lock.yaml", &lock);
    r.write(
        "context.json",
        &json!({"target":"ours","manifests":{".":root,"apps/web":member},
        "configuration":settings,"configurations":[settings,settings,settings],"patches":{}})
        .to_string(),
    );
    r.commit("installed workspace");
    check_workspace(r.0.path(), 0, "installed lock");
    let mut failures = Vec::new();
    for args in [
        &["converge", "HEAD"][..],
        &["repair", "HEAD"],
        &[
            "merge",
            "pnpm-lock.yaml",
            "pnpm-lock.yaml",
            "pnpm-lock.yaml",
            "--context",
            "context.json",
        ],
    ] {
        r.write("pnpm-lock.yaml", &lock);
        let out = r.cmd(CLI, args);
        if !out.status.success() {
            failures.push(format!("{args:?}: {}", report(&out)));
            continue;
        }
        r.write("pnpm-lock.yaml", std::str::from_utf8(&out.stdout).unwrap());
        let check = r.cmd(CLI, &["validate", "--workspace"]);
        if !check.status.success() {
            failures.push(format!("{args:?}: {}", report(&check)));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn writing_mixed_optional_exclusions_preserves_the_installers_choices() {
    let r = Repo::new();
    let settings =
        json!({"packages":[],"pmOnFail":"ignore","ignoredOptionalDependencies":["*","!keep"]});
    let mut failures = Vec::new();
    for (version, recorded, filters_on_install, frozen) in [
        ("10.34.9", json!(["!keep", "*"]), true, 0),
        ("11.21.0", json!(["!keep", "*"]), true, 1),
        ("12.4.0", json!(["*", "!keep"]), false, 1),
        ("12.4.1", json!(["*", "!keep"]), true, 0),
    ] {
        let manifest = json!({"packageManager":format!("pnpm@{version}"),
            "optionalDependencies":{"keep":"1.0.0","dev":"2.0.0"},"devDependencies":{"dev":"1.0.0"}});
        let pin = json!({"specifier":"1.0.0","version":"1.0.0"});
        let (importer, dev_key, dev_snapshot) = if filters_on_install {
            (
                json!({"optionalDependencies":{"keep":pin},"devDependencies":{"dev":pin}}),
                "dev@1.0.0",
                json!({}),
            )
        } else {
            (
                json!({"optionalDependencies":{"keep":pin,"dev":{"specifier":"2.0.0","version":"2.0.0"}}}),
                "dev@2.0.0",
                json!({"optional":true}),
            )
        };
        let lock = json!({"lockfileVersion":"9.0","ignoredOptionalDependencies":recorded,
            "importers":{".": importer},"packages":{"keep@1.0.0":{"resolution":{}},dev_key:{"resolution":{}}},
            "snapshots":{"keep@1.0.0":{"optional":true},dev_key:dev_snapshot}});
        r.write("package.json", &manifest.to_string());
        r.write("pnpm-workspace.yaml", &settings.to_string());
        r.write("pnpm-lock.yaml", &lock.to_string());
        r.write(
            "context.json",
            &json!({"target":"ours","manifests":{".":manifest},"configuration":settings,
            "configurations":[settings,settings,settings],"patches":{}})
            .to_string(),
        );
        r.commit("record the installed graph");
        check_workspace(r.0.path(), frozen, version);
        for args in [
            &["converge", "HEAD"][..],
            &["repair", "HEAD"],
            &[
                "merge",
                "pnpm-lock.yaml",
                "pnpm-lock.yaml",
                "pnpm-lock.yaml",
                "--context",
                "context.json",
            ],
        ] {
            let out = r.cmd(CLI, args);
            if !out.status.success() {
                failures.push(format!("{version} {args:?}: {}", report(&out)));
            } else if graph(&out.stdout)["importers"]["."] != importer {
                failures.push(format!(
                    "{version} {args:?}: {}",
                    graph(&out.stdout)["importers"]["."]
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn validate_uses_the_effective_project_scoped_optional_peers_setting() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_input(
        root,
        "package.json",
        json!({"packageManager":"pnpm@12.21.0"}),
    );
    for (configured, dedupe, recorded, status) in [
        (false, true, true, 1),
        (true, true, false, 1),
        (true, true, true, 0),
        (true, false, false, 0),
        (true, false, true, 1),
    ] {
        write_input(
            root,
            "pnpm-workspace.yaml",
            json!({"packages":[],"pmOnFail":"ignore",
            "projectScopedOptionalPeers":configured,"dedupePeerDependents":dedupe}),
        );
        let mut lock = json!({"lockfileVersion":"9.0","settings":{},"importers":{".":{}}});
        if recorded {
            lock["settings"]["projectScopedOptionalPeers"] = json!(true);
        }
        write_input(root, "pnpm-lock.yaml", lock);
        check_workspace(root, status, (configured, dedupe, recorded));
    }
}

#[test]
fn validate_ignores_a_newer_peer_header_on_versions_that_do_not_check_it() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_input(
        root,
        "pnpm-workspace.yaml",
        "packages: []\npmOnFail: ignore",
    );
    write_input(
        root,
        "pnpm-lock.yaml",
        json!({"lockfileVersion":"9.0",
        "settings":{"projectScopedOptionalPeers":true},"importers":{".":{}}}),
    );
    for (version, status) in [
        ("9.15.9", 0),
        ("10.34.9", 0),
        ("11.28.12", 0),
        ("12.18.0", 0),
        ("12.19.0", 1),
    ] {
        write_input(
            root,
            "package.json",
            json!({"packageManager":format!("pnpm@{version}")}),
        );
        check_workspace(root, status, version);
    }
}

#[test]
fn package_json_overrides_apply_only_to_the_pnpm_versions_that_read_them() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_input(
        root,
        "pnpm-workspace.yaml",
        "packages: []\npmOnFail: ignore",
    );
    for (version, legacy) in [
        ("9.15.9", true),
        ("10.34.9", true),
        ("11.28.12", false),
        ("12.21.0", false),
    ] {
        let rules = json!({"lib":"5.0.0"});
        write_input(
            root,
            "package.json",
            json!({"packageManager":format!("pnpm@{version}"),"pnpm":{"overrides":rules}}),
        );
        let mut lock = json!({"lockfileVersion":"9.0","importers":{".":{}}});
        if legacy {
            lock["overrides"] = rules;
        }
        write_input(root, "pnpm-lock.yaml", lock);
        check_workspace(root, 0, version);
    }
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

#[test]
fn inspect_reads_the_lockfiles_own_workspace_without_git_or_writes() {
    let sandbox = tempfile::tempdir().unwrap();
    let dir = sandbox.path().join("nested");
    fs::create_dir_all(dir.join("packages/host")).unwrap();
    fs::write(
        dir.join("package.json"),
        r#"{"packageManager":"pnpm@10.34.9"}"#,
    )
    .unwrap();
    fs::write(
        dir.join("packages/host/package.json"),
        r#"{"name":"host","version":"2.0.0"}"#,
    )
    .unwrap();
    let input = json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{"plugin":{"specifier":"1","version":"1.0.0"}}},"packages/host":{}},"packages":{"plugin@1.0.0":{"resolution":{},"peerDependencies":{"host":"^1"}}},"snapshots":{"plugin@1.0.0":{"dependencies":{"host":"link:packages/host"}}}}).to_string();
    let path = dir.join("pnpm-lock.yaml");
    fs::write(&path, &input).unwrap();
    let inspect = || {
        Command::new(CLI)
            .current_dir(sandbox.path())
            .args(["inspect", "--json", "nested/pnpm-lock.yaml"])
            .output()
            .unwrap()
    };
    let ok = inspect();
    assert!(ok.status.success(), "{}", report(&ok));
    let result: Value = serde_json::from_slice(&ok.stdout).unwrap();
    assert_eq!(result["peerPolicy"], "pnpm10");
    let finding = &result["peers"][0];
    assert_eq!(finding["resolvedVersion"], "2.0.0");
    assert_eq!(finding["status"], "outOfRange");
    assert_eq!(finding["examplePath"], json!([".", "plugin@1.0.0"]));
    assert_eq!(fs::read_to_string(&path).unwrap(), input);
    fs::write(&path, "lockfileVersion: '9.0'\nsnapshots: []\n").unwrap();
    let invalid = inspect();
    assert_eq!(invalid.status.code(), Some(2));
    assert!(invalid.stdout.is_empty());
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("snapshots"));
}

#[test]
fn an_unpinned_strict_merge_uses_unspecified_peer_policy_consistently() {
    let dir = tempfile::tempdir().unwrap();
    let manifest = json!({"dependencies":{"plugin":"1.0.0","host":"2.0.0"}});
    let raw = json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{"plugin":{"specifier":"1.0.0","version":"1.0.0(host@2.0.0)"},"host":{"specifier":"2.0.0","version":"2.0.0"}}}},"packages":{"plugin@1.0.0":{"resolution":{},"peerDependencies":{"host":"^1"}},"host@2.0.0":{"resolution":{}}},"snapshots":{"plugin@1.0.0(host@2.0.0)":{"dependencies":{"host":"2.0.0"}},"host@2.0.0":{}}});
    fs::write(dir.path().join("pnpm-lock.yaml"), raw.to_string()).unwrap();
    for (pinned, allowed, expected_code) in [
        (false, false, 1),
        (false, true, 1),
        (true, false, 1),
        (true, true, 0),
    ] {
        let mut cfg = json!({"strictPeerDependencies":true});
        if pinned {
            cfg["packageManager"] = json!("pnpm@10.34.9");
        }
        if allowed {
            cfg["peerDependencyRules"] = json!({"allowAny":["host"]});
        }
        let ctx = json!({"target":"ours","configuration":cfg,"configurations":[cfg,cfg,cfg],"patches":{},"manifests":{".":manifest}});
        fs::write(dir.path().join("ctx.json"), ctx.to_string()).unwrap();
        let out = Command::new(CLI)
            .current_dir(dir.path())
            .args([
                "merge",
                "pnpm-lock.yaml",
                "pnpm-lock.yaml",
                "pnpm-lock.yaml",
                "--context",
                "ctx.json",
            ])
            .output()
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(expected_code),
            "pinned={pinned} allowed={allowed}: {}",
            report(&out)
        );
        if expected_code != 0 {
            assert!(String::from_utf8_lossy(&out.stderr).contains("peer"));
        }
    }
    fs::write(
        dir.path().join("pnpm-workspace.yaml"),
        "peerDependencyRules: { allowAny: [host] }\n",
    )
    .unwrap();
    let out = Command::new(CLI)
        .current_dir(dir.path())
        .args(["inspect", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", report(&out));
    let r: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(r["peerPolicy"], "unspecified");
    assert_eq!(r["peers"][0]["disposition"], "unknown");
}

#[test]
fn inspection_reads_versions_only_from_manifests_inside_the_selected_workspace() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    let shared = temp.path().join("shared");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&shared).unwrap();
    fs::write(
        shared.join("package.json"),
        r#"{"name":"host","version":"1.4.0"}"#,
    )
    .unwrap();
    let check = |provider: &str| {
        let pin = format!("link:{provider}");
        let raw = json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{"plugin":{"specifier":"1","version":"1.0.0"}}},provider:{}},
            "packages":{"plugin@1.0.0":{"resolution":{},"peerDependencies":{"host":"^1"}}},"snapshots":{"plugin@1.0.0":{"dependencies":{"host":pin}}}});
        fs::write(root.join("pnpm-lock.yaml"), raw.to_string()).unwrap();
        let out = Command::new(CLI)
            .current_dir(&root)
            .args(["inspect", "--json"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", report(&out));
        let result: Value = serde_json::from_slice(&out.stdout).unwrap();
        let p = &result["peers"][0];
        assert_eq!(p["reason"], "providerVersion");
        assert!(p["resolvedVersion"].is_null());
        assert_eq!(p["bindings"][0]["reference"], pin);
    };
    check("../shared");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&shared, root.join("linked")).unwrap();
        check("linked");
        fs::create_dir(root.join("member")).unwrap();
        std::os::unix::fs::symlink(
            shared.join("package.json"),
            root.join("member/package.json"),
        )
        .unwrap();
        check("member");
    }
}

#[cfg(unix)]
#[test]
fn committed_directory_links_preserve_aliases_and_stop_at_physical_ancestors() {
    use std::os::unix::fs::symlink;
    let repo = Repo::new();
    repo.write("pnpm-workspace.yaml", "packages: ['apps/**']\n");
    repo.write("one/package.json", "{}");
    repo.write("two/package.json", "{}");
    symlink("../two", repo.0.path().join("one/to-two")).unwrap();
    symlink("../one", repo.0.path().join("two/to-one")).unwrap();
    for alias in ["a", "b"] {
        symlink("../one", repo.0.path().join("apps").join(alias)).unwrap();
    }
    repo.git(&["add", "."]);
    // Store raw paths in the index even on filesystems that cannot check them out.
    repo.stage_blob("120000", b"apps/raw", b"../raw-\xff");
    repo.stage_blob("100644", b"raw-\xff/package.json", br#"{"name":"raw"}"#);
    repo.git(&["commit", "-m", "aliases, a directory cycle and a raw path"]);
    let mut cmd = Command::new(CLI);
    cmd.current_dir(repo.0.path()).args(["repair", "HEAD"]);
    let out = output_with_timeout(&mut cmd);
    assert!(out.status.success(), "{}", report(&out));
    let doc = graph(&out.stdout);
    let ids: Vec<_> = doc["importers"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    let expected = std::collections::BTreeSet::from([
        ".",
        "apps/web",
        "apps/a",
        "apps/b",
        "apps/a/to-two",
        "apps/b/to-two",
        "apps/raw",
    ]);
    assert_eq!(
        ids.into_iter().collect::<std::collections::BTreeSet<_>>(),
        expected
    );
}

#[cfg(unix)]
#[test]
fn repair_reads_the_committed_target_of_a_workspace_directory_link() {
    let r = Repo::new();
    r.write(
        "sources/tool/package.json",
        r#"{"name":"tool","dependencies":{"leaf":"link:../../leaf"}}"#,
    );
    let mut doc = graph(r.git(&["show", "HEAD:pnpm-lock.yaml"]).as_bytes());
    for (id, target) in [
        ("apps/tool", "../sources/tool"),
        ("apps/alias", "./../sources/./tool"),
    ] {
        std::os::unix::fs::symlink(target, r.0.path().join(id)).unwrap();
        doc["importers"][id] = json!({"dependencies":{"leaf":{"specifier":"link:../../leaf","version":"link:../../leaf"}}});
    }
    std::os::unix::fs::symlink("./../apps", r.0.path().join("apps/ancestor")).unwrap();
    std::os::unix::fs::symlink("./self", r.0.path().join("apps/self")).unwrap();
    let source = doc.to_string();
    r.write("pnpm-lock.yaml", &source);
    r.commit("include linked workspace");
    fs::remove_file(r.0.path().join("apps/tool")).unwrap();
    fs::remove_file(r.0.path().join("apps/alias")).unwrap();
    r.write("sources/tool/package.json", "{}");
    let out = r.cmd(CLI, &["repair", "HEAD"]);
    assert!(out.status.success(), "{}", report(&out));
    assert_eq!(out.stdout, source.as_bytes());
    std::os::unix::fs::symlink("../../outside", r.0.path().join("apps/escape")).unwrap();
    r.commit("record an external workspace link");
    let outside = r.cmd(CLI, &["repair", "HEAD"]);
    assert!(!outside.status.success());
    assert!(
        report(&outside).contains("leaves the committed Git tree"),
        "{}",
        report(&outside)
    );
}

#[cfg(unix)]
#[test]
fn only_non_utf8_conflicts_reached_through_a_manifest_link_block_the_driver() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    for linked in [true, false] {
        let r = Repo::new();
        // Construct the raw tree entries in Git's index. Some filesystems cannot
        // check out the target filename even though Git can merge its revisions.
        let target = b"tool-\xff.json";
        r.stage_blob(
            "120000",
            b"apps/tool/package.json",
            if linked {
                b"../../tool-\xff.json"
            } else {
                b"../../package.json"
            },
        );
        let revision = |side: &str, parent: &str| {
            r.side(side);
            r.git(&["add", "apps/web/package.json", "pnpm-lock.yaml"]);
            if side == "theirs" {
                let out = Command::new("git")
                    .current_dir(r.0.path())
                    .args(["update-index", "--force-remove", "--"])
                    .arg(OsStr::from_bytes(target))
                    .output()
                    .unwrap();
                assert!(out.status.success(), "{}", report(&out));
            } else {
                r.stage_blob(
                    "100644",
                    target,
                    json!({"name":side}).to_string().as_bytes(),
                );
            }
            fs::copy(r.0.path().join("pnpm-lock.yaml"), r.0.path().join(side)).unwrap();
            let tree = r.git(&["write-tree"]);
            r.git(&["commit-tree", tree.trim(), "-p", parent, "-m", side])
                .trim()
                .to_owned()
        };
        let base = revision("base", "HEAD");
        let ours = revision("ours", &base);
        let theirs = revision("theirs", &base);
        r.git(&["update-ref", "refs/heads/main", &ours]);
        let out = Command::new(CLI)
            .current_dir(r.0.path())
            .env(format!("GITHEAD_{theirs}"), "theirs")
            .args(["driver", "run", "base", "ours", "theirs", "pnpm-lock.yaml"])
            .output()
            .unwrap();
        assert_eq!(out.status.success(), !linked, "{}", report(&out));
        if linked {
            assert!(
                report(&out).contains("resolve dependency configuration first"),
                "{}",
                report(&out)
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn a_shadowed_workspace_manifest_is_never_followed() {
    let r = Repo::new();
    std::os::unix::fs::symlink(
        "/unused-manifest",
        r.0.path().join("apps/web/package.json5"),
    )
    .unwrap();
    r.commit("add a lower-priority manifest link");
    let out = r.cmd(CLI, &["repair", "HEAD"]);
    assert!(out.status.success(), "{}", report(&out));

    let r = Repo::new();
    r.write("outside/unused.json", "{}");
    std::os::unix::fs::symlink(
        "../../outside/unused.json",
        r.0.path().join("apps/web/package.json5"),
    )
    .unwrap();
    std::os::unix::fs::symlink("outside/unused.json", r.0.path().join("package.json5")).unwrap();
    r.commit("link the lower-priority manifest");
    r.git(&["branch", "-f", "topic", "HEAD"]);
    r.branches(|r, side| r.write("outside/unused.json", &json!({"side":side}).to_string()));
    let out = r.cmd("git", &["merge", "--no-edit", "topic"]);
    assert!(!out.status.success());
    assert_eq!(
        r.git(&["diff", "--name-only", "--diff-filter=U"]).trim(),
        "outside/unused.json",
        "{}",
        report(&out)
    );
}

#[cfg(unix)]
#[test]
fn a_lower_priority_manifest_name_can_also_link_a_nested_member_directory() {
    let r = Repo::new();
    r.write(
        "pnpm-workspace.yaml",
        "packages: ['apps/*', 'apps/web/package.json5/*', '!apps/[a/b]']\npmOnFail: ignore\n",
    );
    r.write(
        "sources/collection/nested/package.json",
        r#"{"name":"nested"}"#,
    );
    std::os::unix::fs::symlink(
        "../../sources/collection",
        r.0.path().join("apps/web/package.json5"),
    )
    .unwrap();
    r.commit("add nested workspace member");
    let out = r.cmd(CLI, &["repair", "HEAD"]);
    assert!(out.status.success(), "{}", report(&out));
    assert!(
        graph(&out.stdout)["importers"]
            .get("apps/web/package.json5/nested")
            .is_some()
    );
}

#[cfg(unix)]
#[test]
fn an_unresolved_member_directory_link_blocks_the_lock_even_if_the_preview_has_no_manifest() {
    let r = Repo::new();
    for path in ["old", "empty", "member"] {
        r.write(&format!("sources/{path}/readme"), "tracked");
    }
    r.write("sources/member/package.json", r#"{"name":"member"}"#);
    let link = r.0.path().join("apps/tool");
    std::os::unix::fs::symlink("../sources/old", &link).unwrap();
    r.commit("link to an empty member");
    r.git(&["branch", "-f", "topic", "HEAD"]);
    r.branches(|_, side| {
        fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(
            if side == "ours" {
                "../sources/empty"
            } else {
                "../sources/member"
            },
            &link,
        )
        .unwrap();
    });
    let out = r.cmd("git", &["merge", "--no-edit", "topic"]);
    assert!(!out.status.success());
    assert!(
        r.git(&["diff", "--name-only", "--diff-filter=U"])
            .lines()
            .any(|p| p == "pnpm-lock.yaml"),
        "{}",
        report(&out)
    );
}

#[cfg(unix)]
#[test]
fn an_untracked_link_through_a_regular_file_is_not_a_workspace_directory() {
    let repo = Repo::new();
    repo.write("file", "not a directory");
    std::os::unix::fs::symlink("../file/child", repo.0.path().join("apps/broken")).unwrap();
    for args in [["converge", "HEAD"], ["validate", "--workspace"]] {
        let out = repo.cmd(CLI, &args);
        assert!(out.status.success(), "{}", report(&out));
    }
}

#[cfg(unix)]
#[test]
fn converge_ignores_a_cyclic_directory_symlink_like_pnpm() {
    let r = Repo::new();
    std::os::unix::fs::symlink("self", r.0.path().join("apps/self")).unwrap();
    r.commit("add a symlink cycle");
    let out = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(out.status.success(), "{}", report(&out));
}

#[cfg(unix)]
#[test]
fn a_conflicted_target_manifest_keeps_its_linked_workspaces_lock_unmerged() {
    let r = Repo::new();
    r.write("sources/tool/package.json", r#"{"name":"tool"}"#);
    std::os::unix::fs::symlink("../sources/tool", r.0.path().join("apps/tool")).unwrap();
    r.commit("link the workspace");
    r.git(&["branch", "-f", "topic", "HEAD"]);
    r.branches(|r, side| {
        if side == "ours" {
            r.write("sources/tool/package.json", r#"{"name":"renamed-tool"}"#);
        } else {
            fs::remove_file(r.0.path().join("sources/tool/package.json")).unwrap();
        }
        let mut doc = graph(&fs::read(r.0.path().join("pnpm-lock.yaml")).unwrap());
        if side == "ours" {
            doc["importers"]["apps/tool"] = json!({});
        }
        r.write("pnpm-lock.yaml", &doc.to_string());
    });
    let merge = r.cmd("git", &["merge", "--no-edit", "topic"]);
    assert!(!merge.status.success());
    assert!(
        r.git(&["diff", "--name-only", "--diff-filter=U"])
            .lines()
            .any(|p| p == "pnpm-lock.yaml"),
        "{}",
        report(&merge)
    );
    assert!(
        report(&merge).contains("sources/tool/package.json"),
        "{}",
        report(&merge)
    );
}

#[cfg(unix)]
#[test]
fn converge_checks_the_installed_importer_for_a_new_working_directory_link() {
    for assumed_unchanged in [false, true] {
        let r = Repo::new();
        r.write(
            "sources/tool/package.json",
            r#"{"name":"tool","dependencies":{"local":"link:../../local"}}"#,
        );
        if assumed_unchanged {
            r.write("apps/tool", "regular file in the index");
            r.commit("track an ordinary file");
            r.git(&["update-index", "--assume-unchanged", "apps/tool"]);
            fs::remove_file(r.0.path().join("apps/tool")).unwrap();
        }
        std::os::unix::fs::symlink("../sources/tool", r.0.path().join("apps/tool")).unwrap();
        let out = r.cmd(CLI, &["converge", "HEAD"]);
        assert_eq!(out.status.code(), Some(2), "{}", report(&out));
        assert!(report(&out).contains("apps/tool"));
        let mut doc = graph(r.git(&["show", "HEAD:pnpm-lock.yaml"]).as_bytes());
        doc["importers"]["apps/tool"] = json!({"dependencies":{"local":{"specifier":"link:../../local","version":"link:../../local"}}});
        r.write("pnpm-lock.yaml", &doc.to_string());
        let out = r.cmd(CLI, &["converge", "HEAD"]);
        assert!(out.status.success(), "{}", report(&out));
        let importer = &graph(&out.stdout)["importers"]["apps/tool"];
        assert_eq!(
            importer["dependencies"]["local"]["version"],
            "link:../../local"
        );
    }
}

#[cfg(unix)]
#[test]
fn git_workspace_commands_ignore_unrelated_non_utf8_tree_entries() {
    use std::os::unix::ffi::OsStrExt;
    let r = Repo::new();
    let blob = r.git(&["rev-parse", "HEAD:package.json"]);
    let out = Command::new("git")
        .current_dir(r.0.path())
        .args([
            "update-index",
            "--add",
            "--cacheinfo",
            "100644",
            blob.trim(),
        ])
        .arg(std::ffi::OsStr::from_bytes(b"archive-\xff.bin"))
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", report(&out));
    r.git(&["commit", "-m", "track a binary asset"]);
    for operation in ["repair", "converge"] {
        let out = r.cmd(CLI, &[operation, "HEAD"]);
        assert!(out.status.success(), "{}", report(&out));
    }
}

#[test]
fn newly_declaring_a_runner_migrates_the_workspace_even_without_a_bootstrap_document() {
    let r = Repo::new();
    r.write("package.json", "{}");
    r.write("pnpm-workspace.yaml", "packages: ['apps/*']\n");
    r.commit("start with an unspecified pnpm version");
    r.write("package.json", r#"{"packageManager":"pnpm@10.34.9"}"#);
    r.write(
        "pnpm-workspace.yaml",
        "packages: ['apps/*']\npmOnFail: ignore\n",
    );
    let out = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(out.status.success(), "{}", report(&out));
    assert_eq!(
        graph(&out.stdout),
        graph(r.git(&["show", "HEAD:pnpm-lock.yaml"]).as_bytes())
    );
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
    command
}

#[test]
fn workspace_validation_uses_the_effective_registry_for_implicit_config_tarballs() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_input(root, "package.json", "{}");
    write_input(
        root,
        "pnpm-workspace.yaml",
        "packages: []\nconfigDependencies:\n  tool:\n    integrity: 1.0.0+sha512-fixture\n    tarball: https://private.example/tool/-/tool-1.0.0.tgz\n",
    );
    let boot = json!({"lockfileVersion":"9.0","importers":{".":{"configDependencies":{"tool":{"specifier":"1.0.0","version":"1.0.0"}}}},
        "packages":{"tool@1.0.0":{"resolution":{"integrity":"sha512-fixture"}}},"snapshots":{"tool@1.0.0":{}}});
    write_input(
        root,
        "pnpm-lock.yaml",
        format!("---\n{boot}\n---\nlockfileVersion: '9.0'\nimporters: {{.: {{}}}}\n"),
    );
    for (registry, valid) in [
        ("https://private.example", true),
        ("https://other.example", false),
    ] {
        let out = registry_command(root)
            .env("pnpm_config_registry", registry)
            .args(["validate", "--workspace"])
            .output()
            .unwrap();
        assert_eq!(out.status.success(), valid, "{}", report(&out));
    }
    write_input(
        root,
        "global/pnpm/config.yaml",
        "registry: https://private.example\n",
    );
    let out = registry_command(root)
        .env("XDG_CONFIG_HOME", root.join("global"))
        .args(["validate", "--workspace"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", report(&out));

    let repo = Repo::new();
    repo.write("package.json", "{}");
    repo.write("pnpm-workspace.yaml", "packages: []\n");
    repo.write(
        "pnpm-lock.yaml",
        "lockfileVersion: '9.0'\nimporters: {.: {}}\n",
    );
    repo.commit("no config dependencies");
    for file in ["pnpm-workspace.yaml", "pnpm-lock.yaml"] {
        repo.write(file, &fs::read_to_string(root.join(file)).unwrap());
    }
    let converge = |host| {
        registry_command(repo.0.path())
            .env("pnpm_config_registry", host)
            .args(["converge", "HEAD"])
            .output()
            .unwrap()
    };
    let out = converge("https://private.example");
    assert!(out.status.success(), "{}", report(&out));
    let mismatch = converge("https://other.example");
    assert!(!mismatch.status.success());
    assert!(
        report(&mismatch).contains("bootstrap graph differs from the configuration dependencies"),
        "{}",
        report(&mismatch)
    );

    repo.commit("record the config dependency and implicit tarball");
    let unchanged = converge("https://private.example");
    assert!(unchanged.status.success(), "{}", report(&unchanged));
    assert_eq!(
        unchanged.stdout,
        fs::read(root.join("pnpm-lock.yaml")).unwrap()
    );

    let mut stale = boot.clone();
    stale["packages"]["tool@1.0.0"]["resolution"]["tarball"] =
        json!("https://other.example/tool/-/tool-1.0.0.tgz");
    repo.write(
        "pnpm-lock.yaml",
        &format!("---\n{stale}\n---\nlockfileVersion: '9.0'\nimporters: {{.: {{}}}}\n"),
    );
    repo.commit("record a stale bootstrap artifact");
    let candidate = fs::read_to_string(root.join("pnpm-lock.yaml")).unwrap();
    repo.write("pnpm-lock.yaml", &candidate);
    let converged = converge("https://private.example");
    assert!(converged.status.success(), "{}", report(&converged));
    let lock = Lockfile::try_from(String::from_utf8(converged.stdout).unwrap()).unwrap();
    assert_eq!(
        lock.environment(),
        Lockfile::parse(&candidate).unwrap().environment()
    );

    let cfg = fs::read_to_string(root.join("pnpm-workspace.yaml")).unwrap();
    repo.write(
        "pnpm-workspace.yaml",
        &format!("{cfg}\nregistries: {{default: 'https://other.example'}}\n"),
    );
    let changed = converge("https://private.example");
    assert!(!changed.status.success());
    assert!(
        report(&changed).contains("changed workspace setting registries"),
        "{}",
        report(&changed)
    );

    let mut explicit = boot.clone();
    for (url, valid) in [
        ("https://private.example/tool/-/tool-1.0.0.tgz", true),
        ("https://other.example/custom", false),
    ] {
        explicit["packages"]["tool@1.0.0"]["resolution"]["tarball"] = json!(url);
        write_input(
            root,
            "pnpm-lock.yaml",
            format!("---\n{explicit}\n---\nlockfileVersion: '9.0'\nimporters: {{.: {{}}}}\n"),
        );
        let out = registry_command(root)
            .env("npm_config_userconfig", root)
            .args(["validate", "--workspace"])
            .output()
            .unwrap();
        assert_eq!(out.status.success(), valid, "{url}: {}", report(&out));
        if !valid {
            assert!(
                report(&out).contains("configDependencies differ"),
                "{}",
                report(&out)
            );
        }
    }
}

#[test]
fn merge_can_select_an_explicit_bootstrap_when_another_candidate_needs_registry_settings() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let url = "https://private.example/tool/-/tool-1.0.0.tgz";
    let settings = json!({
        "configDependencies": {"tool": {"integrity": "1.0.0+sha512-fixture", "tarball": url}}
    });
    let context = json!({
        "target": "ours",
        "manifests": {".": {}},
        "configurations": [settings, settings, settings],
        "configuration": settings,
        "patches": {}
    });
    write_input(root, "ctx", context.to_string());
    let mut boot = json!({
        "lockfileVersion": "9.0",
        "importers": {".": {"configDependencies": {"tool": {"specifier": "1.0.0", "version": "1.0.0"}}}},
        "packages": {"tool@1.0.0": {"resolution": {"integrity": "sha512-fixture"}}},
        "snapshots": {"tool@1.0.0": {}}
    });
    let lock =
        |env: &Value| format!("---\n{env}\n---\nlockfileVersion: '9.0'\nimporters: {{.: {{}}}}\n");
    write_input(root, "implicit", lock(&boot));
    boot["packages"]["tool@1.0.0"]["resolution"]["tarball"] = json!(url);
    write_input(root, "explicit", lock(&boot));
    for (ours, theirs) in [("explicit", "implicit"), ("implicit", "explicit")] {
        let out = registry_command(root)
            .env("npm_config_userconfig", root)
            .args(["merge", "implicit", ours, theirs, "--context", "ctx"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", report(&out));
        let result = Lockfile::parse(std::str::from_utf8(&out.stdout).unwrap()).unwrap();
        assert_eq!(
            result.environment().unwrap()["packages"]["tool@1.0.0"]["resolution"]["tarball"],
            url
        );
    }

    boot["packages"]["tool@1.0.0"]["resolution"]["tarball"] =
        json!("https://other.example/tool/-/tool-1.0.0.tgz");
    write_input(root, "wrong", lock(&boot));
    let out = registry_command(root)
        .env("npm_config_userconfig", root)
        .args(["merge", "implicit", "wrong", "wrong", "--context", "ctx"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", report(&out));
    assert!(out.stdout.is_empty());
    let diagnostic = report(&out);
    assert!(
        diagnostic.contains("no bootstrap graph matches"),
        "{diagnostic}"
    );
    assert!(diagnostic.contains(root.to_str().unwrap()), "{diagnostic}");
}

#[test]
fn converge_accepts_a_pnpm_patch_release_upgrade() {
    let r = Repo::new();
    r.write("package.json", r#"{"packageManager":"pnpm@10.34.8"}"#);
    r.commit("pin package manager");
    r.write("package.json", r#"{"packageManager":"pnpm@10.34.9"}"#);
    let out = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(out.status.success(), "{}", report(&out));
    assert_eq!(
        graph(&out.stdout),
        graph(r.git(&["show", "HEAD:pnpm-lock.yaml"]).as_bytes())
    );
}

#[test]
fn converge_replaces_an_invalid_baseline_manager_pin_even_when_the_version_is_unchanged() {
    let repo = Repo::new();
    let project = repo.git(&["show", "HEAD:pnpm-lock.yaml"]);
    let candidate = with_recorded_manager("12.21.0", &project);
    repo.write("package.json", r#"{"packageManager":"pnpm@12.21.0"}"#);
    repo.write("pnpm-workspace.yaml", "packages: ['apps/*']\n");
    repo.write(
        "pnpm-lock.yaml",
        &candidate.replace(r#""specifier":"12.21.0""#, r#""specifier":"12.20.0""#),
    );
    repo.commit("record the same pnpm version with a stale specifier");
    repo.write("pnpm-lock.yaml", &candidate);

    let out = repo.cmd(CLI, &["converge", "HEAD"]);
    assert!(out.status.success(), "{}", report(&out));
    let merged = Lockfile::parse(std::str::from_utf8(&out.stdout).unwrap()).unwrap();
    assert_eq!(
        merged.environment(),
        Lockfile::parse(&candidate).unwrap().environment()
    );
}

#[test]
fn converge_retains_equivalent_qualified_and_plain_pins_for_npm_shorthand() {
    for (target, old_pin, retained) in [
        ("foo", "foo@1.2.0", true),
        ("foo", "1.2.0", true),
        ("other", "other@1.2.0", false),
    ] {
        let repo = Repo::new();
        repo.write("pnpm-workspace.yaml", "packages: []\npmOnFail: ignore\n");
        let writes = |target: &str, version: &str, spec: &str, pin: &str| {
            let key = format!("{target}@{version}");
            repo.write(
                "package.json",
                &json!({"packageManager":"pnpm@12.21.0","dependencies":{"foo":spec}}).to_string(),
            );
            repo.write("pnpm-lock.yaml", &json!({"lockfileVersion":"9.0",
                "importers":{".":{"dependencies":{"foo":{"specifier":spec,"version":pin}}}},
                "packages":{&key:{"resolution":{"integrity":"sha512-fixture"}}},"snapshots":{&key:{}}
            }).to_string());
        };
        writes(target, "1.2.0", &format!("npm:{target}@^1"), old_pin);
        repo.commit("record the baseline dependency");
        writes("foo", "1.3.0", "npm:1", "1.3.0");

        let out = repo.cmd(CLI, &["converge", "HEAD"]);
        assert!(out.status.success(), "{}", report(&out));
        let doc = graph(&out.stdout);
        let dep = &doc["importers"]["."]["dependencies"]["foo"];
        assert_eq!(dep["specifier"], "npm:1");
        assert_eq!(dep["version"], if retained { old_pin } else { "1.3.0" });
    }
}

#[test]
fn inspect_applies_peer_policy_from_update_config() {
    let repo = Repo::new();
    repo.write(
        "pnpm-lock.yaml",
        &json!({
            "lockfileVersion":"9.0",
            "importers":{".":{"dependencies":{"plugin":{"specifier":"1","version":"1.0.0"}}}},
            "packages":{"plugin@1.0.0":{"resolution":{},"peerDependencies":{"host":"^1"}}},
            "snapshots":{"plugin@1.0.0":{}}
        })
        .to_string(),
    );
    let inspect = || {
        let out = repo.cmd(CLI, &["inspect", "--json"]);
        assert!(out.status.success(), "{}", report(&out));
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    assert_eq!(inspect()["peers"][0]["status"], "missing");
    repo.write(".pnpmfile.cjs", "exports.hooks = { updateConfig(options) { options.peerDependencyRules = {ignoreMissing: ['host']}; return options } }");
    assert_eq!(inspect()["peers"][0]["status"], "allowed");
}

#[test]
fn inspect_reads_an_in_tree_peer_provider_without_an_importer() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_input(
        root,
        "vendor/host/package.json",
        r#"{"name":"host","version":"1.0.0"}"#,
    );
    let doc = json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{"plugin":{"specifier":"1","version":"1.0.0"}}}},
        "packages":{"plugin@1.0.0":{"resolution":{},"peerDependencies":{"host":"^1.0.0"}}},
        "snapshots":{"plugin@1.0.0":{"dependencies":{"host":"link:vendor/host"}}}});
    write_input(root, "pnpm-lock.yaml", doc.to_string());
    let inspect = || {
        let out = output_with_timeout(
            Command::new(CLI)
                .current_dir(root)
                .args(["inspect", "--json"]),
        );
        assert!(out.status.success(), "{}", report(&out));
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    assert_eq!(inspect()["peers"], json!([]));
    fs::remove_dir_all(root.join("vendor")).unwrap();
    write_input(root, "vendor", "not a directory");
    let peers = inspect();
    assert_eq!(peers["peers"][0]["status"], "unknown");
    assert_eq!(peers["peers"][0]["reason"], "providerVersion");
    #[cfg(unix)]
    {
        fs::remove_file(root.join("vendor")).unwrap();
        let directory = root.join("vendor/host");
        fs::create_dir_all(&directory).unwrap();
        let fifo = Command::new("mkfifo")
            .arg(directory.join("package.json"))
            .output()
            .unwrap();
        assert!(fifo.status.success(), "{}", report(&fifo));
        let peers = inspect();
        assert_eq!(peers["peers"][0]["status"], "unknown");
        assert_eq!(peers["peers"][0]["reason"], "providerVersion");
    }
}

#[test]
fn workspace_validation_distinguishes_invalid_and_quoted_lock_settings() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_input(root, "package.json", "{}");
    for (settings, workspace, valid) in [
        (json!("default"), json!({}), false),
        (json!({"autoInstallPeers":"fales"}), json!({}), false),
        (json!({"autoInstallPeers":"false"}), json!({}), false),
        (
            json!({"autoInstallPeers":"false"}),
            json!({"autoInstallPeers":false}),
            true,
        ),
    ] {
        write_input(
            root,
            "pnpm-lock.yaml",
            json!({"lockfileVersion":"9.0","settings":settings,"importers":{".":{}}}).to_string(),
        );
        write_input(root, "pnpm-workspace.yaml", workspace.to_string());
        let out = Command::new(CLI)
            .current_dir(root)
            .args(["validate", "--workspace"])
            .output()
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(if valid { 0 } else { 1 }),
            "{settings}: {}",
            report(&out)
        );
    }
}

#[test]
fn git_driver_accepts_bare_relative_destination_filename() {
    let r = Repo::new();
    r.branches(|_, _| {});
    let base_yaml = r.git(&["show", "main~1:pnpm-lock.yaml"]);
    let theirs_yaml = r.git(&["show", "topic:pnpm-lock.yaml"]);
    let topic_oid = r.git(&["rev-parse", "topic"]).trim().to_owned();
    r.write("base.yaml", &base_yaml);
    r.write("theirs.yaml", &theirs_yaml);
    let out = Command::new(CLI)
        .current_dir(r.0.path())
        .args([
            "driver",
            "run",
            "base.yaml",
            "pnpm-lock.yaml",
            "theirs.yaml",
            "pnpm-lock.yaml",
        ])
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(format!("GITHEAD_{topic_oid}"), "topic")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", report(&out));
    let merged = fs::read_to_string(r.0.path().join("pnpm-lock.yaml")).unwrap();
    let doc: Value = serde_saphyr::from_str(&merged).unwrap();
    assert_eq!(
        doc["importers"]["apps/web"]["dependencies"]["left"]["version"],
        "2.0.0"
    );
    assert_eq!(
        doc["importers"]["apps/web"]["devDependencies"]["right"]["version"],
        "3.0.0"
    );
}

#[test]
fn converge_and_repair_support_output_write_diff_and_check_modes() {
    let r = Repo::new();
    let path = r.0.path().join("pnpm-lock.yaml");

    // Clean state: --check exits 0 and --diff prints nothing.
    let clean_check = r.cmd(CLI, &["converge", "HEAD", "--check"]);
    assert_eq!(
        clean_check.status.code(),
        Some(0),
        "{}",
        report(&clean_check)
    );
    assert!(clean_check.stdout.is_empty());
    let clean_diff = r.cmd(CLI, &["converge", "HEAD", "--diff"]);
    assert_eq!(clean_diff.status.code(), Some(0), "{}", report(&clean_diff));
    assert!(clean_diff.stdout.is_empty());

    // Introduce drift in pnpm-lock.yaml.
    r.side("ours");
    let mut drifted = graph(&fs::read(&path).unwrap());
    drifted["importers"]["apps/web"]["devDependencies"]["right"]["version"] = json!("1.5.0");
    for section in ["packages", "snapshots"] {
        let old = drifted[section]
            .as_object_mut()
            .unwrap()
            .remove("right@1.0.0")
            .unwrap();
        drifted[section]["right@1.5.0"] = old;
    }
    r.write("pnpm-lock.yaml", &drifted.to_string());

    // --check reports drift with exit code 1 and does not modify the file.
    let drift_check = r.cmd(CLI, &["converge", "HEAD", "--check"]);
    assert_eq!(
        drift_check.status.code(),
        Some(1),
        "{}",
        report(&drift_check)
    );
    assert!(drift_check.stdout.is_empty());
    assert!(String::from_utf8_lossy(&drift_check.stderr).contains("would change"));

    // --diff prints unified diff without modifying pnpm-lock.yaml.
    let diff = r.cmd(CLI, &["converge", "HEAD", "--diff", "--color=never"]);
    assert!(diff.status.success(), "{}", report(&diff));
    let diff_text = String::from_utf8(diff.stdout).unwrap();
    assert!(diff_text.contains("--- a/pnpm-lock.yaml"), "{diff_text}");
    assert!(diff_text.contains("+++ b/pnpm-lock.yaml"), "{diff_text}");
    assert!(
        diff_text.contains("1.5.0") && diff_text.contains("1.0.0"),
        "{diff_text}"
    );

    // -o writes atomically to another file.
    let out_file = r.0.path().join("out.yaml");
    let to_file = r.cmd(CLI, &["converge", "HEAD", "-o", "out.yaml"]);
    assert!(to_file.status.success(), "{}", report(&to_file));
    assert!(to_file.stdout.is_empty());
    assert_eq!(
        graph(&fs::read(&out_file).unwrap())["importers"]["apps/web"]["devDependencies"]["right"]["version"],
        "1.0.0"
    );

    // -w updates pnpm-lock.yaml in place.
    let write = r.cmd(CLI, &["converge", "HEAD", "--write"]);
    assert!(write.status.success(), "{}", report(&write));
    assert!(write.stdout.is_empty());
    assert_eq!(
        graph(&fs::read(&path).unwrap())["importers"]["apps/web"]["devDependencies"]["right"]["version"],
        "1.0.0"
    );
    assert_eq!(
        r.cmd(CLI, &["converge", "HEAD", "--check"]).status.code(),
        Some(0)
    );
}

#[test]
fn validate_workspace_exit_status_is_independent_of_output_format() {
    let workspace = tempfile::tempdir().unwrap();
    fs::write(
        workspace.path().join("package.json"),
        r#"{"name":"probe","version":"1.0.0","packageManager":"pnpm@10.34.9"}"#,
    )
    .unwrap();
    let lock = workspace.path().join("pnpm-lock.yaml");
    for (contents, status) in [
        (None, 2),
        (Some("lockfileVersion: '8.0'\n"), 2),
        (
            Some(
                "lockfileVersion: '9.0'\nsettings: {autoInstallPeers: true, excludeLinksFromLockfile: false, peersSuffixMaxLength: 999}\nimporters: {'.': {}}\n",
            ),
            1,
        ),
    ] {
        if let Some(text) = contents {
            fs::write(&lock, text).unwrap();
        }
        for format in [&[][..], &["--json"][..], &["--format", "json"][..]] {
            let output = Command::new(CLI)
                .current_dir(workspace.path())
                .args(["validate", "--workspace"])
                .args(format)
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(status), "{}", report(&output));
        }
    }
}

#[test]
fn validate_json_directory_flag_driver_setup_completions_and_man_work() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    let valid = "\
lockfileVersion: '9.0'
importers:
  .: {}
";
    fs::write(ws.join("pnpm-lock.yaml"), valid).unwrap();

    // -C / --directory works from outside the workspace.
    let ok = Command::new(CLI)
        .current_dir(dir.path())
        .args(["-C", ws.to_str().unwrap(), "validate", "--json"])
        .output()
        .unwrap();
    assert_eq!(ok.status.code(), Some(0), "{}", report(&ok));
    let parsed: Value = serde_json::from_slice(&ok.stdout).unwrap();
    assert_eq!(parsed["ok"], true);
    assert_eq!(parsed["issues"], json!([]));

    // --format json works identically and reports graph issues with exit code 1.
    fs::write(
        ws.join("pnpm-lock.yaml"),
        "\
lockfileVersion: '9.0'
importers:
  .:
    dependencies:
      foo:
        specifier: 1.0.0
        version: 1.0.0
packages:
  foo@1.0.0:
    resolution: {tarball: https://example.org/foo-1.0.0.tgz}
snapshots: {}
",
    )
    .unwrap();
    let bad = Command::new(CLI)
        .current_dir(&ws)
        .args(["validate", "--format", "json"])
        .output()
        .unwrap();
    assert_eq!(bad.status.code(), Some(1), "{}", report(&bad));
    let parsed: Value = serde_json::from_slice(&bad.stdout).unwrap();
    assert_eq!(parsed["ok"], false);
    assert!(!parsed["issues"].as_array().unwrap().is_empty());

    // driver setup prints instructions by default and applies git config with --apply.
    let repo = Repo::new();
    let printed = repo.cmd(CLI, &["driver", "setup"]);
    assert!(printed.status.success(), "{}", report(&printed));
    let text = String::from_utf8(printed.stdout).unwrap();
    assert!(text.contains("/pnpm-lock.yaml merge=locksmith"), "{text}");
    assert!(text.contains("driver run %O %A %B %P"), "{text}");

    let applied = repo.cmd(
        CLI,
        &["driver", "setup", "--bin", "custom-locksmith", "--apply"],
    );
    assert!(applied.status.success(), "{}", report(&applied));
    assert_eq!(
        repo.git(&["config", "--local", "merge.locksmith.driver"])
            .trim(),
        "custom-locksmith driver run %O %A %B %P"
    );

    // completions and man subcommands emit non-empty output.
    let comp = Command::new(CLI)
        .args(["completions", "zsh"])
        .output()
        .unwrap();
    assert!(comp.status.success(), "{}", report(&comp));
    assert!(String::from_utf8_lossy(&comp.stdout).contains("locksmith"));

    let man = Command::new(CLI).args(["man"]).output().unwrap();
    assert!(man.status.success(), "{}", report(&man));
    assert!(String::from_utf8_lossy(&man.stdout).contains(".TH locksmith"));

    let sub_man = Command::new(CLI).args(["man", "merge"]).output().unwrap();
    assert!(sub_man.status.success(), "{}", report(&sub_man));
    assert!(String::from_utf8_lossy(&sub_man.stdout).contains(".TH merge"));
}

#[test]
fn driver_setup_quotes_paths_patterns_and_resolves_subdirectory_bins() {
    let repo = Repo::new();

    // Spaces and apostrophes in --bin are shell-escaped inside driver_cmd AND in the printed git config command.
    let bin = "/opt/Bob's Tools/locksmith";
    let printed = repo.cmd(
        CLI,
        &[
            "driver",
            "setup",
            "--bin",
            bin,
            "--lockfile",
            "/apps/my app/pnpm-lock.yaml",
        ],
    );
    assert!(printed.status.success(), "{}", report(&printed));
    let out = String::from_utf8(printed.stdout).unwrap();
    assert!(
        out.contains("\"/apps/my app/pnpm-lock.yaml\" merge=locksmith"),
        "{out}"
    );
    let driver_config_line = out
        .lines()
        .find(|line| line.starts_with("git config --local merge.locksmith.driver "))
        .expect("printed git config driver line");
    let exec = repo.cmd("sh", &["-c", driver_config_line]);
    assert!(exec.status.success(), "{}", report(&exec));
    assert_eq!(
        repo.git(&["config", "--local", "merge.locksmith.driver"])
            .trim(),
        "'/opt/Bob'\\''s Tools/locksmith' driver run %O %A %B %P"
    );

    // Applying stores the properly escaped executable inside merge.locksmith.driver.
    let applied = repo.cmd(CLI, &["driver", "setup", "--bin", bin, "--apply"]);
    assert!(applied.status.success(), "{}", report(&applied));
    assert_eq!(
        repo.git(&["config", "--local", "merge.locksmith.driver"])
            .trim(),
        "'/opt/Bob'\\''s Tools/locksmith' driver run %O %A %B %P"
    );

    // Glob characters without whitespace remain unquoted in .gitattributes.
    let glob = repo.cmd(CLI, &["driver", "setup", "--lockfile", "**/pnpm-lock.yaml"]);
    assert!(glob.status.success(), "{}", report(&glob));
    assert!(
        String::from_utf8(glob.stdout)
            .unwrap()
            .contains("**/pnpm-lock.yaml merge=locksmith")
    );

    // Leading `!` is escaped at the pattern layer, and `%` in --bin is doubled for Git expansion.
    let special = repo.cmd(
        CLI,
        &[
            "driver",
            "setup",
            "--bin",
            "/opt/100%fast/locksmith",
            "--lockfile",
            "!special/pnpm-lock.yaml",
        ],
    );
    assert!(special.status.success(), "{}", report(&special));
    let special_out = String::from_utf8(special.stdout).unwrap();
    assert!(
        special_out.contains("\\!special/pnpm-lock.yaml merge=locksmith"),
        "{special_out}"
    );
    assert!(special_out.contains("100%%fast/locksmith"), "{special_out}");
    let special_space = repo.cmd(
        CLI,
        &["driver", "setup", "--lockfile", "!my app/pnpm-lock.yaml"],
    );
    assert!(special_space.status.success(), "{}", report(&special_space));
    assert!(
        String::from_utf8(special_space.stdout)
            .unwrap()
            .contains("\"\\\\!my app/pnpm-lock.yaml\" merge=locksmith")
    );

    // Running driver setup from a subdirectory resolves local node_modules/.bin/locksmith relative to repo root.
    repo.write("nested/node_modules/.bin/locksmith", "#!/bin/sh\n");
    let sub = Command::new(CLI)
        .current_dir(repo.0.path().join("nested"))
        .args(["driver", "setup"])
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(sub.status.success(), "{}", report(&sub));
    assert!(
        String::from_utf8(sub.stdout)
            .unwrap()
            .contains("./nested/node_modules/.bin/locksmith driver run %O %A %B %P")
    );
}

#[test]
fn repair_write_guards_dirty_worktree_and_repair_check_names_commit() {
    let repo = Repo::new();
    let original = repo.git(&["show", "HEAD:pnpm-lock.yaml"]);
    let mut damaged: Value = serde_json::from_str(&original).unwrap();
    damaged["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("left@1.0.0")
        .unwrap();
    repo.write("pnpm-lock.yaml", &damaged.to_string());
    repo.commit("drop one live snapshot");

    // --check reports the commit ref and commit requirement with exit code 1.
    let check = repo.cmd(CLI, &["repair", "HEAD", "--check"]);
    assert_eq!(check.status.code(), Some(1), "{}", report(&check));
    let stderr = String::from_utf8_lossy(&check.stderr);
    assert!(stderr.contains("HEAD:pnpm-lock.yaml"), "{stderr}");
    assert!(stderr.contains("commit"), "{stderr}");

    // Dirty worktree blocks --write and directs user to --output FILE.
    repo.write("pnpm-lock.yaml", "uncommitted worktree edit\n");
    let blocked = repo.cmd(CLI, &["repair", "HEAD", "--write"]);
    assert_eq!(blocked.status.code(), Some(2), "{}", report(&blocked));
    let stderr = String::from_utf8_lossy(&blocked.stderr);
    assert!(stderr.contains("--output FILE"), "{stderr}");
    assert_eq!(
        fs::read_to_string(repo.0.path().join("pnpm-lock.yaml")).unwrap(),
        "uncommitted worktree edit\n"
    );

    // Matching worktree allows --write in place and preserves file permissions.
    repo.write("pnpm-lock.yaml", &damaged.to_string());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(
            repo.0.path().join("pnpm-lock.yaml"),
            fs::Permissions::from_mode(0o640),
        )
        .unwrap();
    }
    let written = repo.cmd(CLI, &["repair", "HEAD", "--write"]);
    assert!(written.status.success(), "{}", report(&written));
    assert_eq!(
        graph(&fs::read(repo.0.path().join("pnpm-lock.yaml")).unwrap()),
        graph(original.as_bytes())
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(repo.0.path().join("pnpm-lock.yaml"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o640);
    }
}

#[test]
fn cli_help_color_and_golden_structure_stay_consistent() {
    let dir = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        Command::new(CLI)
            .args(args)
            .current_dir(dir.path())
            .output()
            .unwrap()
    };

    // --color=always emits ANSI escapes in clap help; --color=never strips them.
    let colored = run(&["--color=always", "--help"]);
    assert!(colored.status.success());
    assert!(
        String::from_utf8_lossy(&colored.stdout).contains("\x1b["),
        "expected ANSI styling with --color=always"
    );

    let plain = run(&["--color=never", "--help"]);
    assert!(plain.status.success());
    let plain_text = String::from_utf8(plain.stdout).unwrap();
    assert!(!plain_text.contains("\x1b["));
    for expected in [
        "Usage: locksmith [OPTIONS] [COMMAND]",
        "Commands:",
        "Global options:",
        "Examples:",
        "merge",
        "converge",
        "repair",
        "validate",
        "inspect",
        "driver",
        "completions",
        "man",
    ] {
        assert!(
            plain_text.contains(expected),
            "missing {expected:?} in:\n{plain_text}"
        );
    }

    // Short -h is concise and points to --help.
    let short = run(&["--color=never", "-h"]);
    assert!(short.status.success());
    let short_text = String::from_utf8(short.stdout).unwrap();
    assert!(
        short_text.contains("see more with '--help'"),
        "{short_text}"
    );
    assert!(!short_text.contains("Examples:"), "{short_text}");

    // Parse error honors --color=always and --color=never.
    let err_colored = run(&["--color=always", "merge"]);
    assert_eq!(err_colored.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&err_colored.stderr).contains("\x1b["));

    let err_plain = run(&["--color=never", "merge"]);
    assert_eq!(err_plain.status.code(), Some(2));
    assert!(!String::from_utf8_lossy(&err_plain.stderr).contains("\x1b["));
}

#[test]
fn cli_no_orphans_and_canonical_flags_work_across_commands() {
    // 1. validate --no-orphans and --canonical (text and JSON)
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let messy_with_orphan = "\
# comment
lockfileVersion: \"9.0\"
overrides:
  zeta: 1.0.0
  alpha: 2.0.0
packages:
  orphan@1.0.0:
    resolution: {integrity: sha512-orphan}
  live@1.0.0:
    resolution: {integrity: sha512-live}
importers:
  .:
    dependencies:
      live:
        specifier: 1.0.0
        version: 1.0.0
snapshots:
  orphan@1.0.0: {}
  live@1.0.0: {}
";
    write_input(root, "pnpm-lock.yaml", messy_with_orphan);

    // Default validate passes (all references are valid).
    let default_ok = Command::new(CLI)
        .current_dir(root)
        .args(["validate"])
        .output()
        .unwrap();
    assert_eq!(default_ok.status.code(), Some(0), "{}", report(&default_ok));

    // validate --no-orphans fails with exit code 1 and reports orphan paths in JSON.
    let orphan_err = Command::new(CLI)
        .current_dir(root)
        .args(["validate", "--no-orphans", "--json"])
        .output()
        .unwrap();
    assert_eq!(orphan_err.status.code(), Some(1), "{}", report(&orphan_err));
    let parsed: Value = serde_json::from_slice(&orphan_err.stdout).unwrap();
    assert_eq!(parsed["ok"], false);
    assert!(
        parsed["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["path"] == json!(["snapshots", "orphan@1.0.0"]))
    );

    // validate --canonical fails with exit code 1.
    let canonical_err = Command::new(CLI)
        .current_dir(root)
        .args(["validate", "--canonical"])
        .output()
        .unwrap();
    assert_eq!(
        canonical_err.status.code(),
        Some(1),
        "{}",
        report(&canonical_err)
    );

    // 2. merge --canonical emits canonical YAML while preserving overrides order.
    let merged = Command::new(CLI)
        .current_dir(root)
        .args([
            "merge",
            "pnpm-lock.yaml",
            "pnpm-lock.yaml",
            "pnpm-lock.yaml",
            "--canonical",
        ])
        .output()
        .unwrap();
    assert!(merged.status.success(), "{}", report(&merged));
    let merged_yaml = String::from_utf8(merged.stdout).unwrap();
    write_input(root, "merged.yaml", &merged_yaml);
    let merged_ok = Command::new(CLI)
        .current_dir(root)
        .args(["validate", "--no-orphans", "--canonical", "merged.yaml"])
        .output()
        .unwrap();
    assert_eq!(merged_ok.status.code(), Some(0), "{}", report(&merged_ok));
    assert!(
        merged_yaml.find("zeta:").unwrap() < merged_yaml.find("alpha:").unwrap(),
        "overrides order must be preserved:\n{merged_yaml}"
    );

    // 3. repair --no-orphans --canonical cleans a broken unreachable orphan and formats canonically.
    let repo = Repo::new();
    let broken_orphan = "\
lockfileVersion: '9.0'
packages:
  left@1.0.0:
    resolution: {integrity: sha512-left}
  right@1.0.0:
    resolution: {integrity: sha512-right}
  broken-orphan@1.0.0:
    resolution: {integrity: sha512-orphan}
importers:
  .: {}
  apps/web:
    dependencies:
      left: {specifier: 1.0.0, version: 1.0.0}
    devDependencies:
      right: {specifier: ^1.0.0, version: 1.0.0}
snapshots:
  left@1.0.0: {}
  right@1.0.0: {}
  broken-orphan@1.0.0:
    dependencies:
      missing: 9.9.9
";
    repo.write("pnpm-lock.yaml", broken_orphan);
    repo.commit("broken orphan and non-canonical formatting");

    let check_before = repo.cmd(CLI, &["repair", "--no-orphans", "--canonical", "--check"]);
    assert_eq!(
        check_before.status.code(),
        Some(1),
        "{}",
        report(&check_before)
    );
    let repaired = repo.cmd(CLI, &["repair", "--no-orphans", "--canonical", "--write"]);
    assert!(repaired.status.success(), "{}", report(&repaired));
    let valid_after = repo.cmd(CLI, &["validate", "--no-orphans", "--canonical"]);
    assert_eq!(
        valid_after.status.code(),
        Some(0),
        "{}",
        report(&valid_after)
    );
    repo.commit("repaired canonical lockfile");
    let check_after = repo.cmd(CLI, &["repair", "--no-orphans", "--canonical", "--check"]);
    assert_eq!(
        check_after.status.code(),
        Some(0),
        "{}",
        report(&check_after)
    );

    // 4. converge --no-orphans --canonical prunes pre-existing orphans and canonicalizes.
    let valid_orphan = broken_orphan.replace(
        "  broken-orphan@1.0.0:\n    dependencies:\n      missing: 9.9.9",
        "  broken-orphan@1.0.0: {}",
    );
    repo.write("pnpm-lock.yaml", &valid_orphan);
    repo.commit("valid pre-existing orphan");
    let conv_check = repo.cmd(
        CLI,
        &["converge", "HEAD", "--no-orphans", "--canonical", "--check"],
    );
    assert_eq!(conv_check.status.code(), Some(1), "{}", report(&conv_check));
    let conv_write = repo.cmd(
        CLI,
        &["converge", "HEAD", "--no-orphans", "--canonical", "--write"],
    );
    assert!(conv_write.status.success(), "{}", report(&conv_write));
    let conv_valid = repo.cmd(CLI, &["validate", "--no-orphans", "--canonical"]);
    assert_eq!(conv_valid.status.code(), Some(0), "{}", report(&conv_valid));
}

#[test]
fn repair_with_context_repairs_importers_for_pnpmfile_workspaces_and_standalone_files() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let hook_checksum = "sha256-hcrgxuD4yzd6wArCpuECMwsXbpMreZHhRY4a0MX/XXA=";
    let lock = json!({
        "lockfileVersion": "9.0",
        "pnpmfileChecksum": hook_checksum,
        "importers": {
            ".": {},
            "apps/web": {
                "dependencies": {
                    "dep": {"specifier": "^1.0.0", "version": "1.0.0"}
                }
            }
        },
        "packages": {
            "dep@1.0.0": {"resolution": {"integrity": "sha512-dep1"}},
            "dep@2.0.0": {"resolution": {"integrity": "sha512-dep2"}}
        },
        "snapshots": {
            "dep@1.0.0": {},
            "dep@2.0.0": {}
        }
    });
    write_input(root, "pnpm-lock.yaml", &lock);
    let context = json!({
        "manifests": {
            ".": {"private": true},
            "apps/web": {"name": "web", "dependencies": {"dep": "2.0.0"}}
        },
        "configuration": {"pnpmfileChecksum": hook_checksum}
    });
    write_input(root, "repair-ctx.json", &context);

    // Works outside Git on a standalone lockfile path with effective declarations.
    let out = Command::new(CLI)
        .current_dir(root)
        .args(["repair", "pnpm-lock.yaml", "--context", "repair-ctx.json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", report(&out));
    let repaired = graph(&out.stdout);
    assert_eq!(
        repaired["importers"]["apps/web"]["dependencies"]["dep"],
        json!({"specifier": "2.0.0", "version": "2.0.0"})
    );

    // Also works against a Git commit when passed `HEAD --context`.
    let repo = Repo::new();
    repo.write("pnpm-lock.yaml", &lock.to_string());
    repo.commit("lock with active pnpmfile");
    repo.write("repair-ctx.json", &context.to_string());
    let git_out = repo.cmd(CLI, &["repair", "HEAD", "--context", "repair-ctx.json"]);
    assert!(git_out.status.success(), "{}", report(&git_out));
    assert_eq!(
        graph(&git_out.stdout)["importers"]["apps/web"]["dependencies"]["dep"],
        json!({"specifier": "2.0.0", "version": "2.0.0"})
    );

    // A complete effective context needs no readPackage replay when no later hook
    // consumes its state, even when this revision's raw manifests cannot be read.
    use base64::Engine;
    use sha2::{Digest, Sha256};
    let hook = "exports.hooks={readPackage(){throw Error('raw input unavailable')}}";
    let digest = format!(
        "sha256-{}",
        base64::engine::general_purpose::STANDARD.encode(Sha256::digest(hook))
    );
    let mut local_lock = lock.clone();
    local_lock["pnpmfileChecksum"] = json!(digest);
    repo.write(".pnpmfile.cjs", hook);
    repo.write("pnpm-lock.yaml", &local_lock.to_string());
    repo.commit("readPackage requires an external workspace input");
    let mut effective = context.clone();
    effective["configuration"]["pnpmfileChecksum"] = json!(digest);
    effective["manifests"]["."]["packageManager"] = json!("pnpm@10.34.9");
    repo.write("repair-ctx.json", &effective.to_string());
    let raw = repo.cmd(CLI, &["repair", "HEAD"]);
    assert!(
        !raw.status.success()
            && String::from_utf8_lossy(&raw.stderr).contains("raw input unavailable")
    );
    for extra in [vec![], vec!["--allow-network"]] {
        let mut args = vec!["repair", "HEAD", "--context", "repair-ctx.json"];
        args.extend(extra);
        let out = repo.cmd(CLI, &args);
        assert!(out.status.success(), "{}", report(&out));
        assert_eq!(
            graph(&out.stdout)["importers"],
            graph(&git_out.stdout)["importers"]
        );
    }

    // Standalone --write updates the target file path in place.
    let sub_lock = root.join("nested/custom.yaml");
    write_input(root, "nested/custom.yaml", &lock);
    let write_out = Command::new(CLI)
        .current_dir(root)
        .args([
            "repair",
            "nested/custom.yaml",
            "--context",
            "repair-ctx.json",
            "--write",
        ])
        .output()
        .unwrap();
    assert!(write_out.status.success(), "{}", report(&write_out));
    assert_eq!(
        graph(&fs::read(&sub_lock).unwrap())["importers"]["apps/web"]["dependencies"]["dep"],
        json!({"specifier": "2.0.0", "version": "2.0.0"})
    );
}

#[test]
fn workspace_root_supports_cross_directory_subspace_layouts_and_enforces_boundary() {
    let repo = Repo::new();
    let patch_contents = "old\n";
    let patch_hash = "01d09d19c2139a46aebfb577780d123d7396e97201bc7ead210a2ebff8239dee";
    let pin = format!("1.0.0(patch_hash={patch_hash})");

    // Create a cross-directory subspace (e.g. Rush subspace) without a sibling root package.json:
    // lockfile and pnpm-workspace.yaml live under common/temp/subspace-a/,
    // while workspace members live at ../../../apps/* and patches at ../../../common/patches/*.
    repo.write("common/patches/left.patch", patch_contents);
    repo.write(
        "apps/web/package.json",
        r#"{"name":"web","dependencies":{"left":"1.0.0"}}"#,
    );
    repo.write(
        "common/temp/subspace-a/pnpm-workspace.yaml",
        "packages:\n  - '../../../apps/*'\npatchedDependencies:\n  left: '../../../common/patches/left.patch'\n",
    );
    let subspace_lock = json!({
        "lockfileVersion": "9.0",
        "patchedDependencies": {
            "left": {
                "hash": patch_hash,
                "path": "../../../common/patches/left.patch"
            }
        },
        "importers": {
            "../../../apps/web": {
                "dependencies": {
                    "left": {"specifier": "1.0.0", "version": pin}
                }
            }
        },
        "packages": {
            "left@1.0.0": {"resolution": {"integrity": "sha512-left"}}
        },
        "snapshots": {
            format!("left@{pin}"): {}
        }
    });
    let lock_text = subspace_lock.to_string();
    repo.write("common/temp/subspace-a/pnpm-lock.yaml", &lock_text);
    repo.commit("add cross-directory subspace without root manifest");

    // 1. Without --workspace-root, repair rejects parent-directory globs/patches.
    let denied = repo.cmd(CLI, &["-C", "common/temp/subspace-a", "repair", "HEAD"]);
    assert_eq!(denied.status.code(), Some(2), "{}", report(&denied));
    assert!(
        report(&denied).contains("workspace-relative configuration path")
            || report(&denied).contains("escapes the root"),
        "{}",
        report(&denied)
    );

    // 2. With --workspace-root pointing at the monorepo root, validate, repair, and converge succeed.
    let validated = repo.cmd(
        CLI,
        &[
            "--workspace-root",
            ".",
            "validate",
            "--workspace",
            "common/temp/subspace-a/pnpm-lock.yaml",
        ],
    );
    assert!(validated.status.success(), "{}", report(&validated));

    let repaired = repo.cmd(
        CLI,
        &[
            "--workspace-root",
            "../../..",
            "-C",
            "common/temp/subspace-a",
            "repair",
            "HEAD",
        ],
    );
    assert!(repaired.status.success(), "{}", report(&repaired));
    assert_eq!(repaired.stdout, lock_text.as_bytes());

    let converged = repo.cmd(
        CLI,
        &[
            "--workspace-root",
            "../../..",
            "-C",
            "common/temp/subspace-a",
            "converge",
            "HEAD",
        ],
    );
    assert!(converged.status.success(), "{}", report(&converged));
    assert_eq!(converged.stdout, lock_text.as_bytes());

    // 3. Passing a file as --workspace-root is rejected with exit code 2.
    let bad_root = repo.cmd(CLI, &["--workspace-root", "package.json", "validate"]);
    assert_eq!(bad_root.status.code(), Some(2), "{}", report(&bad_root));
    assert!(
        report(&bad_root).contains("not a directory"),
        "{}",
        report(&bad_root)
    );

    // 4. Escaping above --workspace-root is still rejected across validate and repair.
    let escape_ws = repo.cmd(
        CLI,
        &[
            "--workspace-root",
            "common",
            "validate",
            "--workspace",
            "common/temp/subspace-a/pnpm-lock.yaml",
        ],
    );
    assert_eq!(escape_ws.status.code(), Some(2), "{}", report(&escape_ws));
    assert!(
        report(&escape_ws).contains("workspace-relative configuration path")
            || report(&escape_ws).contains("escapes the root"),
        "{}",
        report(&escape_ws)
    );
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

#[test]
fn pnpmfile_reads_helpers_from_the_selected_revision_and_awaits_results() {
    use base64::Engine;
    use sha2::{Digest, Sha256};
    let repo = Repo::new();
    let source = r#"const path = require('node:path')
const fs = require('fs')
const range = require('./rules/read.cjs')
if (!fs.existsSync(process.cwd())) throw Error('missing workspace directory')
if (('NODE_ENV' in process.env) !== (process.env.NODE_ENV !== undefined) ||
    Object.hasOwn(process.env, 'NODE_ENV') !== (process.env.NODE_ENV !== undefined)) throw Error('inconsistent environment')
exports.hooks = {
  preResolution({lockfileDir}) {
    if (path.resolve('.') !== lockfileDir) throw Error('wrong working directory')
  },
  async readPackage(pkg) {
    if (pkg.name === 'web') pkg.dependencies.left = await range()
    return pkg
  }
}"#;
    repo.write(".pnpmfile.cjs", source);
    repo.write(
        "rules/read.cjs",
        "module.exports = async () => require('./policy')",
    );
    repo.write("rules/policy/package.json", r#"{"main":"choice"}"#);
    repo.write("rules/policy/choice/index.json", r#""wrong""#);
    repo.write("rules/policy/choice.json", r#""1.0.0""#);
    record_hook_checksum(
        &repo,
        &format!(
            "sha256-{}",
            base64::engine::general_purpose::STANDARD.encode(Sha256::digest(source))
        ),
    );
    repo.commit("commit hook and its helper");
    let validate = || repo.cmd(CLI, &["validate", "--workspace"]);
    let valid = Command::new(CLI)
        .args(["validate", "--workspace"])
        .current_dir(repo.0.path())
        .env("NODE_ENV", "test")
        .output()
        .unwrap();
    assert!(valid.status.success(), "{}", report(&valid));
    repo.write("rules/policy/choice.json", r#""^1.0.0""#);
    let stale = validate();
    assert_eq!(stale.status.code(), Some(1), "{}", report(&stale));
    let repaired = repo.cmd(CLI, &["repair", "HEAD"]);
    assert!(repaired.status.success(), "{}", report(&repaired));
    assert_eq!(
        graph(&repaired.stdout)["importers"]["apps/web"]["dependencies"]["left"]["specifier"],
        "1.0.0"
    );
    repo.commit("change only the imported rule");
    let repaired = repo.cmd(CLI, &["repair", "HEAD"]);
    assert!(repaired.status.success(), "{}", report(&repaired));
    assert_eq!(
        graph(&repaired.stdout)["importers"]["apps/web"]["dependencies"]["left"]["specifier"],
        "^1.0.0"
    );
    fs::write(repo.0.path().join("pnpm-lock.yaml"), repaired.stdout).unwrap();
    let converged = repo.cmd(CLI, &["converge", "HEAD^"]);
    assert!(converged.status.success(), "{}", report(&converged));
    assert_eq!(
        graph(&converged.stdout)["importers"]["apps/web"]["dependencies"]["left"]["specifier"],
        "^1.0.0"
    );
}

#[test]
fn commonjs_hooks_respect_the_module_format_of_the_resolved_file() {
    let repo = Repo::new();
    let helper = "if (typeof module !== 'undefined') module.exports = {legacy: true}";
    repo.write("rules/helper.js", helper);
    let hook = r#"exports.hooks = {readPackage(pkg) {
      // An optional loader fallback must not authorize a different manifest.
      try { if (!require('./rules/helper').legacy) delete pkg.dependencies.left } catch {}
      return pkg
    }}"#;
    repo.write(".pnpmfile.cjs", hook);
    record_hook_checksum(&repo, &sha256_hook(hook));
    for package_type in ["commonjs", "module"] {
        repo.write(
            "rules/package.json",
            &json!({"type":package_type}).to_string(),
        );
        repo.commit("set the helper package type");
        for args in [["validate", "--workspace"], ["repair", "HEAD"]] {
            let out = repo.cmd(CLI, &args);
            if package_type == "commonjs" {
                assert!(out.status.success(), "{}", report(&out));
            } else {
                assert!(
                    !out.status.success() && out.stdout.is_empty(),
                    "{}",
                    report(&out)
                );
                let error = String::from_utf8_lossy(&out.stderr);
                assert!(
                    error.contains("Synchronous require() of ES module")
                        && error.contains("helper.js"),
                    "{error}"
                );
            }
        }
    }
}

#[test]
fn configured_js_entry_uses_its_package_module_format() {
    let repo = Repo::new();
    let source = "export const hooks = { afterAllResolved() { throw Error('entry executed') } }";
    repo.write("rules/package.json", r#"{"type":"module"}"#);
    repo.write("rules/entry.js", source);
    repo.write(
        "pnpm-workspace.yaml",
        "packages: ['apps/*']\npnpmfile: rules/entry.js\n",
    );
    record_hook_checksum(&repo, &sha256_hook(source));
    repo.commit("configure an ES module with a js extension");
    let out = repo.cmd(CLI, &["repair", "HEAD"]);
    assert!(
        !out.status.success() && out.stdout.is_empty() && report(&out).contains("entry executed"),
        "{}",
        report(&out)
    );
}

#[test]
fn catching_an_esm_require_at_hook_startup_cannot_hide_the_unsupported_input() {
    let repo = Repo::new();
    let hook = "try { require('./rules/helper.js') } catch {}
exports.hooks = {}";
    repo.write(".pnpmfile.cjs", hook);
    repo.write("rules/package.json", "{}");
    repo.write("rules/helper.js", "export const legacy = true");
    record_hook_checksum(&repo, &sha256_hook(hook));
    repo.commit("require an untyped ES module at startup");
    let out = repo.cmd(CLI, &["repair", "HEAD"]);
    assert!(
        !out.status.success() && out.stdout.is_empty(),
        "{}",
        report(&out)
    );
    assert!(
        report(&out).contains("Synchronous require() of ES module"),
        "{}",
        report(&out)
    );
}

#[test]
fn esm_pnpmfile_checks_the_final_lock_and_propagates_hook_failures() {
    use base64::Engine;
    use sha2::{Digest, Sha256};
    let repo = Repo::new();
    repo.write(
        "pnpm-workspace.yaml",
        "packages: ['apps/*']\npnpmfile: .pnpmfile.mjs\n",
    );
    let source = r#"import { message } from './policy/index.js'
export const hooks = {async afterAllResolved(lock) {
  if (lock.importers['apps/web'].specifiers.left !== '1.0.0') throw Error('unexpected lock representation')
  const error = message()
  if (error) throw Error(error)
  return lock
}}"#;
    repo.write(".pnpmfile.mjs", source);
    repo.write("policy/ready.js", "await Promise.resolve()");
    repo.write(
        "policy/rules/text.js",
        "module.exports = file => require('fs').readFileSync(file, 'utf8')",
    );
    repo.write(
        "policy/index.js",
        r#"import './ready.js'
import read from './rules/text.js'
import cachedRead from './rules/cached.cjs'
import path, {join, posix, win32} from 'node:path'
import unix from 'node:path/posix'
import windows from 'path/win32'
if (unix !== posix || windows !== win32 || unix.sep !== '/' || windows.sep !== '\\') throw Error('wrong path dialect')
if (path !== (process.platform === 'win32' ? windows : unix)) throw Error('wrong default path dialect')
const sibling = path.relative(join(process.cwd(), 'apps', 'sdk'), join(process.cwd(), 'packages', 'lib'))
const expected = ['..', '..', 'packages', 'lib'].join(path.sep)
if (path.normalize(sibling) !== expected || join('..', '..', 'packages', 'lib') !== expected) throw Error('lost relative parents')
if (read !== cachedRead) throw Error('CommonJS helper ran twice')
export function message() { return read(join(import.meta.dirname, '..', 'policy.txt')) }"#,
    );
    repo.write(
        "policy/rules/cached.cjs",
        "module.exports = require('./text.js')",
    );
    repo.write("policy.txt", "");
    record_hook_checksum(
        &repo,
        &format!(
            "sha256-{}",
            base64::engine::general_purpose::STANDARD.encode(Sha256::digest(source))
        ),
    );
    for (policy, rules) in [
        (r#"{"type":"module"}"#, r#"{"type":"commonjs"}"#),
        ("{}", "{}"),
    ] {
        repo.write("policy/package.json", policy);
        repo.write("policy/rules/package.json", rules);
        repo.commit("record resolution policy");
        for args in [["validate", "--workspace"], ["repair", "HEAD"]] {
            let clean = repo.cmd(CLI, &args);
            assert!(clean.status.success(), "{policy}: {}", report(&clean));
        }
    }
    repo.write("policy.txt", "release policy rejected the lock");
    repo.commit("reject final resolution");
    let denied = repo.cmd(CLI, &["repair", "HEAD"]);
    assert!(!denied.status.success());
    assert!(denied.stdout.is_empty());
    assert!(
        report(&denied).contains("release policy rejected the lock"),
        "{}",
        report(&denied)
    );
    let file_only = repo.cmd(CLI, &["validate", "pnpm-lock.yaml"]);
    assert!(file_only.status.success(), "{}", report(&file_only));
}

#[test]
fn final_hook_preserves_override_precedence_and_respects_quiet() {
    let repo = Repo::new();
    let rules = json!({"tool@^1":"1.0.0", "tool@>=1 <2":"1.0.1"});
    repo.write(
        "pnpm-workspace.yaml",
        &format!("packages: ['apps/*']\noverrides: {rules}\n"),
    );
    let source = r#"const fs = require('fs');
exports.hooks = {afterAllResolved(lock, ctx) {
  ctx.log('checking override order')
  if (fs.existsSync('reverse')) lock.overrides = Object.fromEntries(Object.entries(lock.overrides).reverse())
  return lock
}}"#;
    repo.write(".pnpmfile.cjs", source);
    let mut lock = graph(repo.git(&["show", "HEAD:pnpm-lock.yaml"]).as_bytes());
    lock["overrides"] = rules;
    lock["pnpmfileChecksum"] = json!(sha256_hook(source));
    repo.write("pnpm-lock.yaml", &lock.to_string());
    let args = ["validate", "--workspace"];
    let normal = repo.cmd(CLI, &args);
    assert!(normal.status.success(), "{}", report(&normal));
    assert!(String::from_utf8_lossy(&normal.stderr).contains("checking override order"));
    let quiet = || repo.cmd(CLI, &["--quiet", "validate", "--workspace"]);
    let clean = quiet();
    assert!(
        clean.status.success() && clean.stdout.is_empty() && clean.stderr.is_empty(),
        "{}",
        report(&clean)
    );
    repo.write("reverse", "");
    let changed = quiet();
    assert!(!changed.status.success() && changed.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&changed.stderr)
            .contains("afterAllResolved changes lockfile overrides"),
        "{}",
        report(&changed)
    );
}

#[test]
fn final_only_hook_checks_the_merged_lock_without_publication_witnesses() {
    for reject in [false, true] {
        let repo = Repo::new();
        let hook = if reject {
            "exports.hooks={afterAllResolved(){throw Error('final policy rejected merge')}}"
        } else {
            "exports.hooks={afterAllResolved(lock){return lock}}"
        };
        let digest = sha256_hook(hook);
        repo.write(".pnpmfile.cjs", hook);
        record_hook_checksum(&repo, &digest);
        repo.commit("final lock policy");
        repo.git(&["branch", "-f", "topic", "HEAD"]);
        repo.branches(|r, _| record_hook_checksum(r, &digest));
        let merged = repo.cmd("git", &["merge", "--no-commit", "topic"]);
        assert_eq!(merged.status.success(), !reject, "{}", report(&merged));
        if reject {
            assert!(
                report(&merged).contains("final policy rejected merge"),
                "{}",
                report(&merged)
            );
        } else {
            assert_both(graph(repo.git(&["show", ":pnpm-lock.yaml"]).as_bytes()));
        }
    }
}

#[test]
fn git_driver_merges_independent_changes_with_a_verified_identity_hook() {
    let hook = "module.exports = { hooks: { readPackage(pkg) { return pkg } } };\n";
    // This is the checksum written by pnpm for the complete module above.
    let digest = "sha256-vo6s4hvCrng+nEeHd4VIGWjq13QkjXvZZ26v4bPPZv4=";
    for (recorded, local_hook, global_hook, success) in [
        (digest, true, false, true),
        ("stale", true, false, false),
        (digest, true, true, false),
        (digest, false, false, false),
    ] {
        let repo = Repo::new();
        if local_hook {
            repo.write(".pnpmfile.cjs", hook);
        }
        if global_hook {
            repo.write(".npmrc", "global-pnpmfile=global.cjs\n");
            repo.write(
                "global.cjs",
                "module.exports = require('./transforms.cjs');\n",
            );
            repo.write(
                "transforms.cjs",
                "module.exports = {hooks:{readPackage(p){return p}}};\n",
            );
        }
        record_hook_checksum(&repo, recorded);
        repo.commit("record repository hook");
        repo.git(&["branch", "-f", "topic", "HEAD"]);
        repo.branches(|r, side| {
            r.write(&format!("src/{side}.ts"), "export {};\n");
            record_hook_checksum(r, recorded);
        });
        let merged = repo.cmd("git", &["merge", "--no-commit", "topic"]);
        assert_eq!(merged.status.success(), success, "{}", report(&merged));
        if success {
            assert_both(graph(repo.git(&["show", ":pnpm-lock.yaml"]).as_bytes()));
        } else {
            assert!(
                report(&merged).contains("effective workspace declarations"),
                "{}",
                report(&merged)
            );
        }
    }
}

#[test]
fn git_driver_keeps_conflict_when_a_hook_can_observe_both_branches() {
    for input in [
        "apps/web/package.json",
        "package.json",
        "versions.json",
        "symlink",
    ] {
        if input == "symlink" && !cfg!(unix) {
            continue;
        }
        let repo = Repo::new();
        let original = repo.git(&["show", "HEAD:apps/web/package.json"]);
        let manifest = original.replace("\n}\n", ",\n  \"version\": \"1.0.0\"\n}\n");
        repo.write("apps/web/package.json", &manifest);
        let source = match input {
            "versions.json" => "require('./versions.json').version",
            "package.json" => "require('./package.json').version",
            _ => "p.version",
        };
        if input == "symlink" {
            #[cfg(unix)]
            {
                let path = repo.0.path().join("apps/web/package.json");
                repo.write("manifest-store/package.json", &manifest);
                fs::remove_file(&path).unwrap();
                std::os::unix::fs::symlink("../../manifest-store/package.json", path).unwrap();
            }
        }
        let hook = format!(
            "module.exports={{hooks:{{readPackage(p){{if(p.name==='web' && {source}==='2.0.0' && p.dependencies.left==='2.0.0') p.dependencies.extra='1.0.0';return p}}}}}};\n"
        );
        repo.write(".pnpmfile.cjs", &hook);
        let checksum = match source {
            "require('./versions.json').version" => {
                "sha256-J7CuT+Ji+Nt0u1/QvW5tahDkq9OCdM6/lZmKMaOukM8="
            }
            "require('./package.json').version" => {
                "sha256-qv8Zsk2dNkSbWhae5xaELIxGrvfltVLBhLMcsh+GcdU="
            }
            _ => "sha256-m98TZkZWzcmCOGgsWR5sV1zmjDeAX3uRLKACTAEQnv4=",
        };
        let changed = if input == "symlink" {
            "apps/web/package.json"
        } else {
            input
        };
        if changed != "apps/web/package.json" {
            repo.write(
                changed,
                r#"{"version":"1.0.0","packageManager":"pnpm@10.34.9"}"#,
            );
        }
        record_hook_checksum(&repo, checksum);
        repo.commit("workspace before either input changed");
        repo.git(&["branch", "-f", "topic", "HEAD"]);
        let contents = fs::read_to_string(repo.0.path().join(changed)).unwrap();
        repo.write(
            changed,
            &contents
                .replace(r#""version": "1.0.0""#, r#""version": "2.0.0""#)
                .replace(r#""version":"1.0.0""#, r#""version":"2.0.0""#),
        );
        pin_right(&repo, "1.1.0");
        repo.commit("change the other hook input");
        repo.git(&["switch", "topic"]);
        repo.side("ours");
        repo.write(
            "apps/web/package.json",
            &manifest.replace(r#""left": "1.0.0""#, r#""left": "2.0.0""#),
        );
        record_hook_checksum(&repo, checksum);
        repo.commit("upgrade the dependency");
        repo.git(&["switch", "main"]);
        let out = repo.cmd("git", &["merge", "--no-commit", "topic"]);
        assert_eq!(out.status.code(), Some(1), "{input}: {}", report(&out));
        assert!(
            report(&out).contains("dependencies / extra"),
            "{input}: {}",
            report(&out)
        );
        assert_eq!(
            repo.git(&["ls-files", "-u", "--", "pnpm-lock.yaml"])
                .lines()
                .count(),
            3
        );
    }
}

#[test]
fn git_driver_requires_checkout_independent_publication_transforms_across_edits() {
    use base64::Engine;
    use sha2::{Digest, Sha256};

    // These callbacks behave identically on the workspace projects. Only the
    // manifest-only policies can witness publications across checkouts.
    let mut many_rules = String::from("const pin = p => {");
    for id in 0..512 {
        many_rules.push_str(&format!(
            "if (p.name === 'package-{id}') {{ p.dependencies.child = '2.0.0' }}\n"
        ));
    }
    many_rules.push_str("return p.dependencies.child || '1.0.0' };");
    let hooks = [
        (many_rules.as_str(), "pin(p)", true),
        (
            "const pin = v => v.startsWith('2.') ? '2.0.0' : '1.0.0';",
            "pin(p.version)",
            true,
        ),
        (
            "const pin = () => require('./choice.json').v;",
            "pin()",
            false,
        ),
        (
            "let count = 0; const pin = () => String(++count);",
            "pin()",
            false,
        ),
    ];
    for (helper, value, reusable) in hooks {
        let repo = Repo::new();
        let hook = format!(
            "{helper}\nexports.hooks = {{ readPackage(p) {{ if (p.name === 'widget') p.dependencies.child = {value}; return p }} }}"
        );
        let digest = format!(
            "sha256-{}",
            base64::engine::general_purpose::STANDARD.encode(Sha256::digest(&hook))
        );
        repo.write(".pnpmfile.cjs", &hook);
        repo.write("choice.json", r#"{"v":"1.0.0"}"#);
        record_hook_checksum(&repo, &digest);
        repo.commit("record publication policy");
        repo.git(&["branch", "-f", "topic", "HEAD"]);
        repo.branches(|repo, side| {
            repo.write(&format!("src/{side}.ts"), "export {}");
            if side == "ours" {
                repo.write("choice.json", r#"{"v":"2.0.0"}"#);
            }
            record_hook_checksum(repo, &digest);
        });
        let merge = repo.cmd("git", &["merge", "--no-commit", "topic"]);
        assert_eq!(
            merge.status.success(),
            reusable,
            "{helper}: {}",
            report(&merge)
        );
        if reusable {
            assert_both(graph(repo.git(&["show", ":pnpm-lock.yaml"]).as_bytes()));
        } else {
            assert!(
                report(&merge).contains("verified package records"),
                "{}",
                report(&merge)
            );
        }
    }
}

#[test]
fn git_repair_uses_an_explicit_parent_with_a_verified_identity_hook() {
    let repo = Repo::new();
    let hook = "module.exports={hooks:{readPackage(pkg){return pkg}}}";
    let checksum = sha256_hook(hook);
    let manifest =
        json!({"name":"app","packageManager":"pnpm@10.33.2","dependencies":{"widget":"1.0.0"}});
    repo.write(".pnpmfile.cjs", hook);
    repo.write("pnpm-workspace.yaml", "packages: []\n");
    repo.write("package.json", &manifest.to_string());
    let mut lock = json!({"lockfileVersion":"9.0","pnpmfileChecksum":checksum,
        "importers":{".":{"dependencies":{"widget":{"specifier":"1.0.0","version":"1.0.0"}}}},
        "packages":{"widget@1.0.0":{"resolution":{}},"child@1.0.0":{"resolution":{}}},
        "snapshots":{"widget@1.0.0":{"dependencies":{"child":"1.0.0"}},"child@1.0.0":{}}});
    let parent = lock.to_string();
    let snapshot = lock["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("widget@1.0.0")
        .unwrap();
    repo.write("pnpm-lock.yaml", &lock.to_string());
    repo.commit("record the incomplete graph");
    let external = repo.git(&["rev-parse", "HEAD"]);
    repo.write("pnpm-lock.yaml", &parent);
    repo.commit("record the complete graph");
    repo.write("pnpm-lock.yaml", &lock.to_string());
    repo.commit("drop the snapshot");

    let digest = json!({"pnpmfileChecksum":checksum});
    for (revision, parent_config, accepted) in [
        (
            external.trim(),
            json!({"pnpmfileChecksum":{".pnpmfile.cjs":hook}}),
            true,
        ),
        (external.trim(), digest.clone(), false),
        ("HEAD", digest.clone(), true),
    ] {
        repo.write(
            "context.json",
            &json!({"manifests":{".":manifest},"configuration":digest,
            "parents":[{"yaml":parent,"configuration":parent_config}]})
            .to_string(),
        );
        let out = repo.cmd(CLI, &["repair", revision, "--context", "context.json"]);
        assert_eq!(out.status.success(), accepted, "{}", report(&out));
        if accepted {
            assert_eq!(graph(&out.stdout)["snapshots"]["widget@1.0.0"], snapshot);
        } else {
            assert!(out.stdout.is_empty());
        }
    }

    // A merge can have distinct Git parents with identical hook and lock inputs.
    let empty = json!({"lockfileVersion":"9.0","pnpmfileChecksum":checksum,"importers":{".":{}}});
    let mut explicit = json!({"manifests":{".":manifest},"configuration":digest,
        "parents":[{"yaml":parent,"configuration":digest},
            {"yaml":empty.to_string(),"configuration":{"pnpmfileChecksum":{".pnpmfile.cjs":hook}}}]});
    for different in [false, true] {
        repo.write("pnpm-lock.yaml", &parent);
        if different {
            repo.write(
                "pnpm-workspace.yaml",
                "packages: []\ncatalog: {unused: ^1}\n",
            );
        }
        repo.git(&["add", "pnpm-lock.yaml", "pnpm-workspace.yaml"]);
        let tree = repo.git(&["write-tree"]);
        let sibling = repo.git(&[
            "commit-tree",
            tree.trim(),
            "-p",
            external.trim(),
            "-m",
            "second parent",
        ]);
        repo.git(&[
            "restore",
            "--source=HEAD",
            "--staged",
            "--worktree",
            "pnpm-workspace.yaml",
        ]);
        lock["importers"]["."] = json!({});
        repo.write("pnpm-lock.yaml", &lock.to_string());
        repo.git(&["add", "pnpm-lock.yaml"]);
        let damaged = repo.git(&["write-tree"]);
        let merge = repo.git(&[
            "commit-tree",
            damaged.trim(),
            "-p",
            "HEAD^",
            "-p",
            sibling.trim(),
            "-m",
            "lost importer pin",
        ]);
        repo.write("context.json", &explicit.to_string());
        let out = repo.cmd(CLI, &["repair", merge.trim(), "--context", "context.json"]);
        assert!(out.status.success(), "{}", report(&out));
        assert_eq!(graph(&out.stdout)["snapshots"]["widget@1.0.0"], snapshot);
        if !different {
            let mut unavailable = empty.clone();
            unavailable
                .as_object_mut()
                .unwrap()
                .remove("pnpmfileChecksum");
            let absent = json!({"yaml":unavailable.to_string()});
            for gaps in [1, 2] {
                let mut ctx = explicit.clone();
                let mut parents = vec![absent.clone(); gaps];
                parents.push(explicit["parents"][0].clone());
                ctx["parents"] = json!(parents);
                repo.write("context.json", &ctx.to_string());
                let out = repo.cmd(CLI, &["repair", merge.trim(), "--context", "context.json"]);
                if gaps == 1 {
                    assert!(out.status.success(), "{}", report(&out));
                    assert_eq!(graph(&out.stdout)["snapshots"]["widget@1.0.0"], snapshot);
                } else {
                    assert!(
                        !out.status.success()
                            && out.stdout.is_empty()
                            && report(&out).contains("two-parent merge"),
                        "{}",
                        report(&out)
                    );
                }
            }
        }
        if different {
            explicit["parents"][0]["configuration"]["catalog"] = json!({"third":"^1"});
            repo.write("context.json", &explicit.to_string());
            let out = repo.cmd(CLI, &["repair", merge.trim(), "--context", "context.json"]);
            assert!(
                !out.status.success()
                    && out.stdout.is_empty()
                    && report(&out).contains("different Git configurations"),
                "{}",
                report(&out)
            );
        }
    }
}

#[test]
fn repair_can_reuse_transformed_parent_records_across_unrelated_edits() {
    use base64::Engine;
    use sha2::{Digest, Sha256};
    let repo = Repo::new();
    let hook = r#"
const path = require('node:path')
const choose = value => value.startsWith('2.') ? 'two' : 'one'
function preResolution(options) {
  const normalize = dir => path.resolve(dir).replace(/[/\\]+$/, '')
  if (normalize(options.lockfileDir) !== normalize(process.cwd())) throw new Error('wrong directory')
}
function readPackage(manifest) {
  if (manifest.name === 'widget') {
    delete manifest.dependencies.unused
    manifest.dependencies[ 'child' ] = choose(manifest.version) === 'one' ? '1.0.0' : '2.0.0'
  }
  return manifest
}
module.exports = {hooks: {readPackage, preResolution}}
"#;
    let checksum = format!(
        "sha256-{}",
        base64::engine::general_purpose::STANDARD.encode(Sha256::digest(hook))
    );
    let manifest =
        json!({"name":"app","packageManager":"pnpm@10.33.2","dependencies":{"widget":"1.0.0"}});
    repo.write("package.json", &manifest.to_string());
    repo.write(".pnpmfile.cjs", hook);
    repo.write("pnpm-workspace.yaml", "packages: []\n");
    let mut lock = json!({
        "lockfileVersion":"9.0","pnpmfileChecksum":checksum,
        "importers":{".":{"dependencies":{"widget":{"specifier":"1.0.0","version":"1.0.0"}}}},
        "packages":{"widget@1.0.0":{"resolution":{}},"child@1.0.0":{"resolution":{}}},
        "snapshots":{"widget@1.0.0":{"dependencies":{"child":"1.0.0"}},"child@1.0.0":{}}
    });
    let parent_yaml = lock.to_string();
    repo.write("pnpm-lock.yaml", &parent_yaml);
    repo.commit("record transformed publication");
    lock["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("widget@1.0.0");
    repo.write("pnpm-lock.yaml", &lock.to_string());
    repo.write("app.ts", "export const ready = true");
    repo.commit("drop a snapshot while editing application code");
    repo.write(
        "context.json",
        &json!({"manifests":{".":manifest},"configuration":{"pnpmfileChecksum":checksum}})
            .to_string(),
    );
    for args in [
        vec!["repair", "HEAD"],
        vec!["repair", "HEAD", "--context", "context.json"],
    ] {
        let out = repo.cmd(CLI, &args);
        assert!(out.status.success(), "{}", report(&out));
        assert_eq!(
            graph(&out.stdout)["snapshots"]["widget@1.0.0"]["dependencies"],
            json!({"child":"1.0.0"})
        );
    }
    let matching = json!({"pnpmfileChecksum":checksum});
    repo.write(
        "context.json",
        &json!({"manifests":{".":manifest},"configuration":matching,
            "parents":[{"yaml":parent_yaml,"configuration":matching}]})
        .to_string(),
    );
    let repaired = repo.cmd(CLI, &["repair", "HEAD", "--context", "context.json"]);
    assert!(repaired.status.success(), "{}", report(&repaired));
    assert_eq!(
        graph(&repaired.stdout)["snapshots"]["widget@1.0.0"]["dependencies"],
        json!({"child":"1.0.0"})
    );

    // The parent used the default peer policy. An explicit context must not
    // relabel its snapshots with the target revision's different policy.
    repo.git(&["switch", "-c", "different-peer-policy", "HEAD^"]);
    repo.write("pnpm-lock.yaml", &lock.to_string());
    repo.write(
        "pnpm-workspace.yaml",
        "packages: []\ndedupePeerDependents: false\n",
    );
    repo.commit("change peer policy and drop the snapshot");
    let settings = json!({"pnpmfileChecksum":checksum,"dedupePeerDependents":false});
    let explicit = json!({"manifests":{".":manifest}, "configuration":settings,
        "parents":[{"yaml":parent_yaml, "configuration":settings}]});
    repo.write("context.json", &explicit.to_string());
    let rejected = repo.cmd(CLI, &["repair", "HEAD", "--context", "context.json"]);
    assert!(
        !rejected.status.success() && rejected.stdout.is_empty(),
        "{}",
        report(&rejected)
    );
}

#[test]
fn git_repair_context_matches_effective_extension_inputs() {
    // Recorded by pnpm 10 and 12 with these two extension rules.
    let extension_checksum = "sha256-0HiZYzM/BYV0DbAOGcsI9LFnGaL/lcWvahdwmrTUvF8=";
    let extensions = json!({
        "widget":{"dependencies":{"z":"^1","a":"^2"},"peerDependenciesMeta":{"host":{"optional":true}}},
        "widget@1":{"dependencies":{"z":"^3"}}
    });
    let reversed_rules = json!({"widget@1":extensions["widget@1"], "widget":extensions["widget"]});
    let mut reordered_deps = extensions.clone();
    reordered_deps["widget"]["dependencies"] = json!({"a":"^2","z":"^1"});
    let mut reordered_groups = extensions.clone();
    reordered_groups["widget"] = json!({"peerDependenciesMeta":extensions["widget"]["peerDependenciesMeta"],"dependencies":extensions["widget"]["dependencies"]});
    let repo = Repo::new();
    let hook = "module.exports={hooks:{readPackage(p){return p}}}";
    let checksum = sha256_hook(hook);
    repo.write("hook.cjs", hook);
    let check = |version: &str, stored: Option<&Value>, cases: &[(Option<&Value>, bool)]| {
        let manifest = json!({"private":true,"packageManager":format!("pnpm@{version}")});
        let mut settings = json!({"packages":[],"pnpmfile":"hook.cjs","pmOnFail":"ignore"});
        if let Some(rules) = stored {
            settings["packageExtensions"] = rules.clone();
        }
        let mut lock =
            json!({"lockfileVersion":"9.0","pnpmfileChecksum":checksum,"importers":{".":{}}});
        if stored.is_some_and(|rules| !rules.as_object().unwrap().is_empty()) {
            lock["packageExtensionsChecksum"] = json!(extension_checksum);
        }
        repo.write("package.json", &manifest.to_string());
        repo.write("pnpm-workspace.yaml", &settings.to_string());
        repo.write("pnpm-lock.yaml", &lock.to_string());
        repo.commit("workspace extension inputs");
        for &(supplied, matches) in cases {
            settings
                .as_object_mut()
                .unwrap()
                .remove("packageExtensions");
            if let Some(rules) = supplied {
                settings["packageExtensions"] = rules.clone();
            }
            settings["pnpmfileChecksum"] = json!(checksum);
            repo.write(
                "context.json",
                &json!({"configuration":settings,"manifests":{".":manifest}}).to_string(),
            );
            let result = repo.cmd(CLI, &["repair", "HEAD", "--context", "context.json"]);
            assert_eq!(
                result.status.success(),
                matches,
                "{version} {supplied:?}: {}",
                report(&result)
            );
            if !matches {
                assert!(
                    result.stdout.is_empty()
                        && String::from_utf8_lossy(&result.stderr)
                            .contains("pnpmfile configuration")
                );
            }
        }
    };
    check(
        "10.33.0",
        None,
        &[(Some(&json!({})), true), (Some(&extensions), false)],
    );
    check("10.33.0", Some(&json!({})), &[(None, true)]);
    check(
        "10.33.0",
        Some(&extensions),
        &[
            (None, false),
            (Some(&reordered_groups), true),
            (Some(&reordered_deps), false),
        ],
    );
    check(
        "12.15.0",
        Some(&extensions),
        &[
            (Some(&reordered_deps), true),
            (Some(&reversed_rules), false),
        ],
    );

    // A hook can copy a range from the extended manifest. Reordering these rules
    // changes both z and the hook-added child from ^1 to ^3 at widget@1.0.0.
    let hook = "module.exports={hooks:{readPackage(p){if(p.name==='widget')p.dependencies.child=p.dependencies.z;return p}}}";
    let checksum = sha256_hook(hook);
    repo.write("hook.cjs", hook);
    let manifest =
        json!({"name":"app","packageManager":"pnpm@10.33.0","dependencies":{"widget":"1.0.0"}});
    repo.write("package.json", &manifest.to_string());
    let mut settings = json!({"packages":[],"pnpmfile":"hook.cjs","packageExtensions":extensions});
    repo.write("pnpm-workspace.yaml", &settings.to_string());
    let mut lock = json!({"lockfileVersion":"9.0","pnpmfileChecksum":checksum,
        "packageExtensionsChecksum":extension_checksum,
        "importers":{".":{"dependencies":{"widget":{"specifier":"1.0.0","version":"1.0.0"}}}}});
    for key in ["widget@1.0.0", "z@1.0.0", "a@2.0.0", "child@1.0.0"] {
        lock["packages"][key] = json!({"resolution":{}});
        lock["snapshots"][key] = json!({});
    }
    lock["snapshots"]["widget@1.0.0"] =
        json!({"dependencies":{"a":"2.0.0","z":"1.0.0","child":"1.0.0"}});
    let parent = lock.to_string();
    repo.write("pnpm-lock.yaml", &parent);
    repo.commit("record the original extended publication");
    lock["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("widget@1.0.0");
    settings["packageExtensions"] = reversed_rules;
    repo.write("pnpm-workspace.yaml", &settings.to_string());
    repo.write("pnpm-lock.yaml", &lock.to_string());
    repo.commit("reorder overlapping extension rules and drop the snapshot");
    settings["pnpmfileChecksum"] = json!(checksum);
    repo.write(
        "context.json",
        &json!({"configuration":settings,"manifests":{".":manifest},
        "parents":[{"yaml":parent,"configuration":settings}]})
        .to_string(),
    );
    for args in [
        vec!["repair", "HEAD"],
        vec!["repair", "HEAD", "--context", "context.json"],
    ] {
        let result = repo.cmd(CLI, &args);
        assert!(
            !result.status.success() && result.stdout.is_empty(),
            "{}",
            report(&result)
        );
    }
}

#[test]
fn repair_only_recovers_a_hook_processed_snapshot_from_matching_git_inputs() {
    let repo = Repo::new();
    let hook = "module.exports={hooks:{readPackage(p){if(p.name==='widget')p.dependencies.child=require('./choice.json').v;return p}}};\n";
    let checksum = "sha256-cM+tJM8QGDCCpqZUY4stQxv9hClBcRUat6PSjgNA8s0=";
    // Changing the file read by the hook leaves the recorded checksum intact.
    let cfg = json!({"packages":[],"pnpmfile":"external.cjs"});
    let manifest =
        json!({"name":"root","packageManager":"pnpm@10.33.2","dependencies":{"widget":"1.0.0"}});
    repo.write("ws/external.cjs", hook);
    repo.write("ws/choice.json", r#"{"v":"1.0.0"}"#);
    repo.write("ws/package.json", &manifest.to_string());
    repo.write("ws/pnpm-workspace.yaml", &cfg.to_string());
    let mut lock = json!({
        "lockfileVersion":"9.0","pnpmfileChecksum":checksum,
        "importers":{".":{"dependencies":{"widget":{"specifier":"1.0.0","version":"1.0.0"}}}},
        "packages":{"widget@1.0.0":{"resolution":{"integrity":"sha512-widget"}},"child@1.0.0":{"resolution":{"integrity":"sha512-child"}}},
        "snapshots":{"widget@1.0.0":{"dependencies":{"child":"1.0.0"}},"child@1.0.0":{}}
    });
    let parent_yaml = lock.to_string();
    repo.write("ws/pnpm-lock.yaml", &lock.to_string());
    repo.commit("complete parent snapshot");
    repo.git(&["branch", "-f", "topic", "HEAD"]);
    lock["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("widget@1.0.0");
    for (branch, changed) in [("main", false), ("topic", true)] {
        repo.git(&["switch", branch]);
        if changed {
            repo.write("ws/choice.json", r#"{"v":"2.0.0"}"#);
        }
        repo.write("ws/pnpm-lock.yaml", &lock.to_string());
        repo.commit("missing widget snapshot");
        let dir = tempfile::tempdir().unwrap();
        let ctx = dir.path().join("effective.json");
        fs::write(&ctx, json!({"manifests":{".":manifest},"configuration":{"packages":[],"pnpmfile":"external.cjs","pnpmfileChecksum":checksum}}).to_string()).unwrap();
        let explicit = dir.path().join("explicit.json");
        let mut with_parent: Value = serde_json::from_slice(&fs::read(&ctx).unwrap()).unwrap();
        with_parent["parents"] =
            json!([{"yaml":parent_yaml,"configuration":with_parent["configuration"]}]);
        fs::write(&explicit, with_parent.to_string()).unwrap();
        let digest_only = dir.path().join("digest.json");
        with_parent["configuration"]
            .as_object_mut()
            .unwrap()
            .remove("pnpmfile");
        with_parent["parents"][0]["configuration"]
            .as_object_mut()
            .unwrap()
            .remove("pnpmfile");
        fs::write(&digest_only, with_parent.to_string()).unwrap();
        for args in [
            vec!["-C", "ws", "repair", "HEAD"],
            vec![
                "-C",
                "ws",
                "repair",
                "HEAD",
                "--context",
                ctx.to_str().unwrap(),
            ],
            vec![
                "-C",
                "ws",
                "repair",
                "HEAD",
                "--context",
                explicit.to_str().unwrap(),
            ],
            vec![
                "-C",
                "ws",
                "repair",
                "HEAD",
                "--context",
                digest_only.to_str().unwrap(),
            ],
        ] {
            let result = repo.cmd(CLI, &args);
            if changed {
                assert_eq!(result.status.code(), Some(1), "{}", report(&result));
                assert!(result.stdout.is_empty());
            } else {
                assert!(result.status.success(), "{}", report(&result));
                assert_eq!(
                    graph(&result.stdout)["snapshots"]["widget@1.0.0"]["dependencies"]["child"],
                    "1.0.0"
                );
            }
        }
        let standalone = repo.cmd(
            CLI,
            &[
                "repair",
                "ws/pnpm-lock.yaml",
                "--context",
                explicit.to_str().unwrap(),
            ],
        );
        assert_eq!(standalone.status.code(), Some(1), "{}", report(&standalone));
        assert!(standalone.stdout.is_empty());
    }
}

#[test]
fn workspace_root_normalizes_duplicate_cross_directory_importer_paths() {
    let repo = Repo::new();
    let web = "apps/web";
    let legacy = "apps/legacy";
    let sibling = "../sibling/apps/api";
    let outer = "../../other/group/apps/lib";
    for (path, name) in [
        (web, "web"),
        (legacy, "legacy"),
        (sibling, "api"),
        (outer, "lib"),
    ] {
        repo.write(
            &format!("level/work/{path}/package.json"),
            &json!({"name":name,"dependencies":{"left":"1.0.0"}}).to_string(),
        );
    }
    let check = |version: &str, patterns: &[&str], expected: &[&str]| {
        let case = format!("pnpm {version} {patterns:?}");
        repo.write(
            "level/work/package.json",
            &json!({"private":true,"packageManager":format!("pnpm@{version}")}).to_string(),
        );
        repo.write(
            "level/work/pnpm-workspace.yaml",
            &json!({"packages":patterns,"pmOnFail":"ignore"}).to_string(),
        );
        let mut importers = json!({".": {}});
        for id in expected {
            importers[id] =
                json!({"dependencies":{"left":{"specifier":"1.0.0","version":"1.0.0"}}});
        }
        let lock = json!({
            "lockfileVersion":"9.0", "importers":importers,
            "packages":{"left@1.0.0":{"resolution":{"integrity":"sha512-left"}}},
            "snapshots":{"left@1.0.0":{}}
        })
        .to_string();
        repo.write("level/work/pnpm-lock.yaml", &lock);
        repo.commit(&case);
        for args in [
            ["validate", "--workspace"],
            ["repair", "HEAD"],
            ["converge", "HEAD"],
        ] {
            let out = repo.cmd(
                CLI,
                &[
                    "--workspace-root",
                    "../..",
                    "-C",
                    "level/work",
                    args[0],
                    args[1],
                ],
            );
            assert!(out.status.success(), "{case} {args:?}: {}", report(&out));
            if args[0] != "validate" {
                assert_eq!(out.stdout, lock.as_bytes(), "{case} {args:?}");
            }
        }
    };

    // These memberships come from lockfiles generated by each runner.
    for version in ["9.15.2", "10.11.0", "10.11.1", "10.33.2", "12.15.0"] {
        let fast_glob = version.starts_with('9');
        let tinyglobby = version.starts_with("10.");
        let folds_parents = matches!(version, "10.11.1" | "10.33.2");
        let both = [web, legacy];
        let just_web = [web];
        let just_sibling = [sibling];
        let just_outer = [outer];
        let neighbors = [web, legacy, sibling];
        let all = [web, legacy, sibling, outer];
        check(
            version,
            &["apps/*", "../work/apps/*", "!apps/legacy"],
            if fast_glob { &both } else { &just_web },
        );
        check(
            version,
            &["apps/*", "../work/apps/*", "!../work/apps/legacy"],
            if folds_parents { &just_web } else { &both },
        );
        check(
            version,
            &["../*/apps/*"],
            if tinyglobby {
                &just_sibling
            } else {
                &neighbors
            },
        );
        check(
            version,
            &["../../*/*/apps/*"],
            if tinyglobby { &just_outer } else { &all },
        );
        check(
            version,
            &["../{work,sibling}/apps/*"],
            if tinyglobby {
                &just_sibling
            } else {
                &neighbors
            },
        );
    }
}

fn check_merge_snapshot_recovery(rootless: bool) {
    // 1. Merge-commit duplicate snapshot recovery works with --context.
    let repo = Repo::new();
    if rootless {
        repo.git(&["rm", "package.json"]);
    } else {
        repo.write("package.json", "{}");
    }
    let root = if rootless { "" } else { "  .: {}\n" };
    repo.write("pnpm-workspace.yaml", "packages: ['apps/*']\n");
    repo.write("apps/web/package.json", "{}");
    repo.write(
        "pnpm-lock.yaml",
        &format!("lockfileVersion: '9.0'\nimporters:\n{root}  apps/web: {{}}\n"),
    );
    repo.commit("start without widget");
    repo.git(&["branch", "-f", "topic", "HEAD"]);

    let snapshot =
        |version: &str| format!("  widget@1.0.0:\n    dependencies:\n      child: {version}\n");
    let make_lock = |snapshots: &str| {
        format!(
            "lockfileVersion: '9.0'\n\
importers:\n{root}  apps/web:\n    dependencies:\n      widget: {{specifier: 1.0.0, version: 1.0.0}}\n\
packages:\n  child@1.0.0: {{resolution: {{integrity: sha512-child-one}}}}\n  child@2.0.0: {{resolution: {{integrity: sha512-child-two}}}}\n  widget@1.0.0: {{resolution: {{integrity: sha512-widget}}}}\n\
snapshots:\n  child@1.0.0: {{}}\n  child@2.0.0: {{}}\n{snapshots}"
        )
    };
    let ours = snapshot("1.0.0");
    let theirs = snapshot("2.0.0");
    for (branch, snap) in [("main", &ours), ("topic", &theirs)] {
        repo.git(&["switch", branch]);
        repo.write(
            "apps/web/package.json",
            r#"{"dependencies":{"widget":"1.0.0"}}"#,
        );
        repo.write("pnpm-lock.yaml", &make_lock(snap));
        repo.commit(branch);
    }
    repo.git(&["switch", "main"]);
    repo.git(&["merge", "-s", "ours", "--no-commit", "topic"]);
    repo.write("pnpm-lock.yaml", &make_lock(&format!("{theirs}{ours}")));
    repo.commit("merge with conflicting duplicate snapshot");

    let mut merge_ctx = json!({
        "rootless": rootless,
        "manifests": {
            ".": {},
            "apps/web": {"dependencies": {"widget": "1.0.0"}}
        },
        "configuration": {}
    });
    if rootless {
        merge_ctx["manifests"].as_object_mut().unwrap().remove(".");
    }
    repo.write("merge-ctx.json", &merge_ctx.to_string());
    for args in [
        vec!["repair", "HEAD"],
        vec!["repair", "HEAD", "--context", "merge-ctx.json"],
    ] {
        let recovered = repo.cmd(CLI, &args);
        assert!(recovered.status.success(), "{}", report(&recovered));
        assert_eq!(recovered.stdout, make_lock(&ours).as_bytes());
    }
}

#[test]
fn repair_with_context_reuses_merge_recovery_workspace_root_and_commit_npmrc() {
    for rootless in [false, true] {
        check_merge_snapshot_recovery(rootless);
    }
    // 2. --context honors --workspace-root when loading parent commit configs with ../ hooks.
    let sub_repo = Repo::new();
    sub_repo.write("shared.cjs", "module.exports = { hooks: {} };\n");
    sub_repo.write(
        "sub/package.json",
        r#"{"private":true,"packageManager":"pnpm@10.34.9"}"#,
    );
    sub_repo.write(
        "sub/pnpm-workspace.yaml",
        "packages: []\npnpmfile: '../shared.cjs'\n",
    );
    let good_lock = json!({
        "lockfileVersion": "9.0",
        "pnpmfileChecksum": "sha256-dS522kUCN9FHUHk8JODaJjlMeNKVaNv8hwk1JhcGjEY=",
        "importers": {
            ".": {
                "dependencies": {
                    "left": {"specifier": "1.0.0", "version": "1.0.0"}
                }
            }
        },
        "packages": {
            "left@1.0.0": {"resolution": {"integrity": "sha512-left"}}
        },
        "snapshots": {
            "left@1.0.0": {}
        }
    });
    sub_repo.write("sub/pnpm-lock.yaml", &good_lock.to_string());
    sub_repo.commit("parent with intact snapshot and parent-relative pnpmfile");

    let mut missing_snap = good_lock.clone();
    missing_snap["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("left@1.0.0");
    sub_repo.write("sub/pnpm-lock.yaml", &missing_snap.to_string());
    sub_repo.commit("drop snapshot in child commit");

    let sub_ctx = json!({
        "manifests": {".": {"private": true, "packageManager": "pnpm@10.34.9", "dependencies": {"left": "1.0.0"}}},
        "configuration": {"pnpmfileChecksum": "sha256-dS522kUCN9FHUHk8JODaJjlMeNKVaNv8hwk1JhcGjEY="}
    });
    sub_repo.write("sub/ctx.json", &sub_ctx.to_string());
    let recovered_parent = sub_repo.cmd(
        CLI,
        &[
            "--workspace-root",
            "..",
            "-C",
            "sub",
            "repair",
            "HEAD",
            "--context",
            "ctx.json",
        ],
    );
    assert!(
        recovered_parent.status.success(),
        "{}",
        report(&recovered_parent)
    );
    assert_eq!(
        graph(&recovered_parent.stdout)["snapshots"],
        good_lock["snapshots"]
    );

    // 3. Git repair --context reads .npmrc from the target commit rather than uncommitted worktree .npmrc.
    let rc_repo = Repo::new();
    rc_repo.write("package.json", "{}");
    rc_repo.write(
        "pnpm-workspace.yaml",
        "packages: []\nconfigDependencies:\n  tool:\n    integrity: 1.0.0+sha512-fixture\n    tarball: https://private.example/tool/-/tool-1.0.0.tgz\n",
    );
    rc_repo.write(".npmrc", "registry=https://private.example\n");
    let boot = json!({
        "lockfileVersion": "9.0",
        "importers": {".": {"configDependencies": {"tool": {"specifier": "1.0.0", "version": "1.0.0"}}}},
        "packages": {"tool@1.0.0": {"resolution": {"integrity": "sha512-fixture"}}},
        "snapshots": {"tool@1.0.0": {}}
    });
    let rc_lock = format!("---\n{boot}\n---\nlockfileVersion: '9.0'\nimporters: {{.: {{}}}}\n");
    rc_repo.write("pnpm-lock.yaml", &rc_lock);
    rc_repo.commit("commit with private registry .npmrc");
    // Dirty the working tree .npmrc to a different registry; commit repair must ignore it.
    rc_repo.write(".npmrc", "registry=https://other.example\n");
    let rc_ctx = json!({
        "manifests": {".": {}},
        "configuration": {
            "configDependencies": {
                "tool": {
                    "integrity": "1.0.0+sha512-fixture",
                    "tarball": "https://private.example/tool/-/tool-1.0.0.tgz"
                }
            }
        }
    });
    rc_repo.write("rc-ctx.json", &rc_ctx.to_string());
    let rc_out = registry_command(rc_repo.0.path())
        .args(["repair", "HEAD", "--context", "rc-ctx.json"])
        .output()
        .unwrap();
    assert!(rc_out.status.success(), "{}", report(&rc_out));
    assert_eq!(rc_out.stdout, rc_lock.as_bytes());
}

#[test]
fn a_lock_only_commit_cannot_witness_external_or_lock_dependent_hooks() {
    let repo = Repo::new();
    repo.write("pnpm-workspace.yaml", "packages: []\n");
    repo.write(
        "package.json",
        r#"{"name":"root","packageManager":"pnpm@10.33.2","dependencies":{"widget":"1.0.0"}}"#,
    );
    for condition in [
        "process.env.NODE_ENV === 'production'",
        "require('fs').readFileSync('pnpm-lock.yaml','utf8').includes('marker')",
        "'toString' in p",
    ] {
        let hook = format!(
            "exports.hooks={{readPackage(p){{if(p.name==='widget' && ({condition})) p.dependencies.child='1.0.0';return p}}}}"
        );
        repo.write(".pnpmfile.cjs", &hook);
        let mut lock = json!({"lockfileVersion":"9.0","pnpmfileChecksum":sha256_hook(&hook),"importers":{".":{"dependencies":{"widget":{"specifier":"1.0.0","version":"1.0.0"}}}},"packages":{"widget@1.0.0":{"resolution":{}},"child@1.0.0":{"resolution":{}}},"snapshots":{"widget@1.0.0":{"dependencies":{"child":"1.0.0"}},"child@1.0.0":{}}});
        repo.write("pnpm-lock.yaml", &format!("# marker\n{}", lock));
        repo.commit("parent with a transformed publication");
        lock["snapshots"]
            .as_object_mut()
            .unwrap()
            .remove("widget@1.0.0");
        repo.write("pnpm-lock.yaml", &lock.to_string());
        repo.commit("remove snapshot and marker");
        let result = repo.cmd(CLI, &["repair", "HEAD"]);
        assert!(
            !result.status.success() && result.stdout.is_empty(),
            "{condition}: {}",
            report(&result)
        );
    }
}

#[test]
fn global_only_hook_runs_with_the_checksum_format_of_the_project_runner() {
    let repo = Repo::new();
    repo.write("pnpm-workspace.yaml", "packages: []\n");
    repo.write(
        "global.cjs",
        "exports.hooks={updateConfig(c){console.log('ran global updateConfig');return c},readPackage(p){p.dependencies.left='1.0.0';return p}}",
    );
    let empty = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    for (version, digest) in [
        ("9.15.2", None),
        ("10.12.4", None),
        ("10.13.0-beta.0", None),
        ("10.13.0", Some(empty)),
        ("10.14.0-beta.0", Some(empty)),
    ] {
        repo.write(
            "package.json",
            &json!({"name":"root","packageManager":format!("pnpm@{version}")}).to_string(),
        );
        repo.write(".npmrc", "global-pnpmfile=global.cjs\n");
        let mut lock = json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{"left":{"specifier":"1.0.0","version":"1.0.0"}}}},"packages":{"left@1.0.0":{"resolution":{}}},"snapshots":{"left@1.0.0":{}}});
        if let Some(hash) = digest {
            lock["pnpmfileChecksum"] = json!(hash);
        }
        repo.write("pnpm-lock.yaml", &lock.to_string());
        let result = repo.cmd(CLI, &["validate", "--workspace"]);
        assert!(result.status.success(), "{version}: {}", report(&result));
        assert_eq!(
            String::from_utf8_lossy(&result.stderr).contains("ran global updateConfig"),
            digest.is_some(),
            "{version}"
        );
        if digest.is_some() {
            lock.as_object_mut().unwrap().remove("pnpmfileChecksum");
        } else {
            lock["pnpmfileChecksum"] = json!(empty);
        }
        repo.write("pnpm-lock.yaml", &lock.to_string());
        let mismatch = repo.cmd(CLI, &["validate", "--workspace"]);
        assert_eq!(mismatch.status.code(), Some(1), "{}", report(&mismatch));
        assert!(
            report(&mismatch).contains("pnpmfileChecksum differs"),
            "{}",
            report(&mismatch)
        );
    }
    for (exports, digest) in [
        ("module.exports={}", None),
        ("module.exports={hooks:{}}", Some(empty)),
    ] {
        repo.write("global.cjs", exports);
        let mut lock = json!({"lockfileVersion":"9.0","importers":{".":{}}});
        if let Some(digest) = digest {
            lock["pnpmfileChecksum"] = json!(digest);
        }
        repo.write("pnpm-lock.yaml", &lock.to_string());
        let out = repo.cmd(CLI, &["validate", "--workspace"]);
        assert!(out.status.success(), "{}", report(&out));
    }
    repo.write(".npmrc", "global-pnpmfile=global.cjs\nglobal-pnpmfile=\n");
    repo.write(
        "pnpm-lock.yaml",
        r#"{"lockfileVersion":"9.0","importers":{".":{}}}"#,
    );
    let result = repo.cmd(CLI, &["validate", "--workspace"]);
    assert!(result.status.success(), "{}", report(&result));

    repo.write(".npmrc", "global-pnpmfile=../global.cjs\n");
    let result = repo.cmd(CLI, &["validate", "--workspace"]);
    assert!(!result.status.success());
    assert!(
        report(&result).contains(
            "global-pnpmfile \"../global.cjs\" must resolve inside the selected workspace root"
        ),
        "{}",
        report(&result)
    );
}

#[test]
fn git_context_checks_a_hook_registered_as_both_global_and_local() {
    let repo = Repo::new();
    let root = json!({"name":"app","packageManager":"pnpm@10.34.9"});
    let empty = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    repo.write("package.json", &root.to_string());
    repo.write(
        "pnpm-workspace.yaml",
        "packages: []\npnpmfile: global.cjs\n",
    );
    repo.write(".npmrc", "global-pnpmfile=./global.cjs\n");
    repo.write(
        "global.cjs",
        "exports.hooks={afterAllResolved(){throw Error('revision veto')}}",
    );
    repo.write(
        "pnpm-lock.yaml",
        &json!({"lockfileVersion":"9.0","pnpmfileChecksum":empty,"importers":{".":{}}}).to_string(),
    );
    repo.commit("one global and local entry");
    repo.write("context.json", &json!({"manifests":{".":root},"configuration":{"globalPnpmfile":"global.cjs","pnpmfile":"global.cjs","pnpmfileChecksum":empty}}).to_string());
    let out = repo.cmd(CLI, &["repair", "HEAD", "--context", "context.json"]);
    assert!(
        !out.status.success() && out.stdout.is_empty() && report(&out).contains("revision veto"),
        "{}",
        report(&out)
    );
    let stale = sha256_hook("other revision");
    repo.write("global.cjs", "throw Error('unrelated hook loaded')");
    record_hook_checksum(&repo, &stale);
    repo.commit("complete lock from another hook configuration");
    repo.write("context.json", &json!({"manifests":{".":root},"configuration":{"globalPnpmfile":"global.cjs","pnpmfile":"global.cjs","pnpmfileChecksum":stale}}).to_string());
    let out = repo.cmd(CLI, &["repair", "HEAD", "--context", "context.json"]);
    assert!(out.status.success(), "{}", report(&out));
}

#[test]
fn git_and_disk_hooks_resolve_indexes_and_internal_links() {
    let repo = Repo::new();
    let mut source = String::from(
        "const fs=require('fs'); if(require('./policy')!=='json-index') throw Error('wrong index'); if(require('./both')!=='js-index') throw Error('wrong precedence');",
    );
    repo.write("rules", "module.exports='exact'");
    repo.write("rules.js", "throw Error('ignored fallback')");
    source.push_str("if(require('./rules')!=='exact') throw Error('wrong extensionless file');");
    repo.write("explicit.cjs", "module.exports=3");
    repo.write("both.cjs", "module.exports='unexpected extension'");
    source.push_str("if(require('./explicit.cjs')!==3) throw Error('explicit cjs');");
    repo.write("policy/index.json", "\u{feff}\"json-index\"");
    repo.write("both/index.json", r#""json-index""#);
    repo.write("both/index.js", "module.exports='js-index'");
    #[cfg(unix)]
    {
        repo.write("dir/inner/data", "x");
        repo.write("dir/policy.txt", "physical");
        repo.write("policy.txt", "lexical");
        std::os::unix::fs::symlink("dir/inner", repo.0.path().join("nested")).unwrap();
        source.push_str("if(fs.readFileSync('nested/../policy.txt','utf8')!=='physical' || !fs.existsSync('nested/../inner/data')) throw Error('fs traversal');");
        repo.write(r"literal\name", "backslash");
        std::os::unix::fs::symlink("policy", repo.0.path().join("linked")).unwrap();
        source.push_str(r"if(fs.readFileSync('literal\\name','utf8') !== 'backslash' || require('./linked') !== 'json-index') throw Error('wrong linked or literal path');");
    }
    source.push_str("let directoryRead=false;try{fs.readFileSync(process.cwd(),'utf8');directoryRead=true}catch{} if(!fs.existsSync(process.cwd()) || directoryRead) throw Error('invalid directory handling'); exports.hooks={};");
    repo.write(".pnpmfile.cjs", &source);
    record_hook_checksum(&repo, &sha256_hook(&source));
    repo.commit("module resolution");
    for args in [["validate", "--workspace"], ["repair", "HEAD"]] {
        let result = repo.cmd(CLI, &args);
        assert!(result.status.success(), "{}", report(&result));
    }
    #[cfg(unix)]
    {
        fs::remove_file(repo.0.path().join("nested")).unwrap();
        let target = repo.0.path().join("dir/inner").canonicalize().unwrap();
        std::os::unix::fs::symlink(target, repo.0.path().join("nested")).unwrap();
        let result = repo.cmd(CLI, &["validate", "--workspace"]);
        assert!(result.status.success(), "{}", report(&result));
    }
}

#[test]
fn omitted_repair_reference_uses_git_even_with_a_file_named_head() {
    let repo = Repo::new();
    let lock = repo.git(&["show", "HEAD:pnpm-lock.yaml"]);
    let member = repo.git(&["show", "HEAD:apps/web/package.json"]);
    repo.write(
        "ctx.json",
        &json!({"manifests":{".":{},"apps/web":serde_json::from_str::<Value>(&member).unwrap()}})
            .to_string(),
    );
    repo.write("HEAD", "invalid lockfile");
    let out = repo.cmd(CLI, &["repair", "--context", "ctx.json"]);
    assert!(out.status.success(), "{}", report(&out));
    assert_eq!(graph(&out.stdout), graph(lock.as_bytes()));
    for path in ["HEAD", "./HEAD"] {
        let out = repo.cmd(CLI, &["repair", path, "--context", "ctx.json"]);
        assert!(
            !out.status.success() && out.stdout.is_empty(),
            "{}",
            report(&out)
        );
    }
}

#[test]
fn rootless_context_must_explicitly_allow_removing_the_root_importer() {
    let repo = Repo::new();
    repo.write(
        "small.yaml",
        r#"{"lockfileVersion":"9.0","importers":{".":{},"apps/web":{}}}"#,
    );
    for rootless in [false, true] {
        let mut context = json!({"manifests":{"apps/web":{"name":"web"}}});
        if rootless {
            context["rootless"] = json!(true);
        }
        repo.write("context.json", &context.to_string());
        let out = repo.cmd(CLI, &["repair", "small.yaml", "--context", "context.json"]);
        if rootless {
            assert!(out.status.success(), "{}", report(&out));
            assert_eq!(graph(&out.stdout)["importers"], json!({"apps/web":{}}));
        } else {
            assert!(
                !out.status.success()
                    && out.stdout.is_empty()
                    && report(&out).contains("missing root package manifest"),
                "{}",
                report(&out)
            );
        }
    }
}

#[test]
fn repair_preserves_unreachable_metadata_gaps_during_after_all_resolved() {
    let repo = Repo::new();
    let url = "https://example.test/tool(v1).tgz";
    let key = format!("tool@{url}");
    let hook = "exports.hooks={afterAllResolved(lock){if(!lock.packages['tool@https://example.test/tool(v1).tgz']?.resolution.tarball)throw Error('missing tarball');return lock}}";
    repo.write("pnpm-workspace.yaml", "packages: []");
    repo.write(
        "package.json",
        &json!({"name":"root","packageManager":"pnpm@10.33.2","dependencies":{"tool":url}})
            .to_string(),
    );
    repo.write(".pnpmfile.cjs", hook);
    let mut lock = json!({"lockfileVersion":"9.0","pnpmfileChecksum":sha256_hook(hook),"importers":{".":{"dependencies":{"tool":{"specifier":url,"version":url}}}},"packages":{&key:{"resolution":{"tarball":url},"version":"1.0.0"}},"snapshots":{&key:{},"orphan@1.0.0":{}}});
    repo.write("pnpm-lock.yaml", &lock.to_string());
    repo.commit("record tarball and unrelated orphan");
    let out = repo.cmd(CLI, &["repair", "HEAD"]);
    assert!(out.status.success(), "{}", report(&out));
    assert_eq!(out.stdout, lock.to_string().as_bytes());
    lock["packages"] = json!({});
    repo.write("pnpm-lock.yaml", &lock.to_string());
    repo.git(&["add", "."]);
    // An isolated root commit supplies no parent from which to recover the metadata.
    let tree = repo.git(&["write-tree"]);
    let commit = repo.git(&[
        "commit-tree",
        tree.trim(),
        "-m",
        "missing reachable metadata",
    ]);
    let out = repo.cmd(CLI, &["repair", commit.trim()]);
    assert!(
        !out.status.success() && out.stdout.is_empty(),
        "{}",
        report(&out)
    );
}

#[test]
fn tinyglobby_does_not_fold_a_character_class_that_spells_the_directory_name() {
    let repo = Repo::new();
    for (dir, name) in [
        ("work[ab]", "literal"),
        ("worka", "alpha"),
        ("workb", "beta"),
    ] {
        repo.write(
            &format!("{dir}/apps/{name}/package.json"),
            &json!({"name":name}).to_string(),
        );
    }
    repo.write(
        "work[ab]/package.json",
        r#"{"name":"root","packageManager":"pnpm@10.33.2"}"#,
    );
    repo.write(
        "work[ab]/pnpm-workspace.yaml",
        "packages: ['../work[ab]/apps/*']",
    );
    repo.write("work[ab]/pnpm-lock.yaml",r#"{"lockfileVersion":"9.0","importers":{".":{},"../worka/apps/alpha":{},"../workb/apps/beta":{}}}"#);
    repo.commit("members selected by pnpm 10.33.2");
    for args in [["validate", "--workspace"], ["repair", "HEAD"]] {
        let result = repo.cmd(
            CLI,
            &["--workspace-root", "..", "-C", "work[ab]", args[0], args[1]],
        );
        assert!(result.status.success(), "{}", report(&result));
        if args[0] == "repair" {
            assert_eq!(
                graph(&result.stdout)["importers"],
                json!({".":{},"../worka/apps/alpha":{},"../workb/apps/beta":{}})
            );
        }
    }
}

#[test]
fn missing_hook_reports_canonical_order_for_the_selected_runner() {
    let repo = Repo::new();
    repo.write("package.json", r#"{"packageManager":"pnpm@9.15.2"}"#);
    let doc = json!({"lockfileVersion":"9.0","pnpmfileChecksum":"recorded","importers":{".":{"optionalDependencies":{"opt":{"specifier":"1.0.0","version":"1.0.0"}},"devDependencies":{"dev":{"specifier":"1.0.0","version":"1.0.0"}}}},"packages":{"dev@1.0.0":{"resolution":{}},"opt@1.0.0":{"resolution":{}}},"snapshots":{"dev@1.0.0":{},"opt@1.0.0":{}}});
    let lock = Lockfile::parse(&doc.to_string()).unwrap();
    repo.write(
        "pnpm-lock.yaml",
        &lock
            .to_yaml(locksmith::FormatOptions {
                canonical: true,
                pnpm_major: Some(9),
            })
            .unwrap(),
    );
    let result = repo.cmd(CLI, &["validate", "--workspace", "--canonical"]);
    assert_eq!(result.status.code(), Some(2), "{}", report(&result));
    assert!(
        report(&result).contains("source for the recorded pnpmfile"),
        "{}",
        report(&result)
    );
    let override_version = repo.cmd(
        CLI,
        &[
            "validate",
            "--workspace",
            "--canonical",
            "--pnpm-version",
            "10.33.2",
        ],
    );
    assert_eq!(
        override_version.status.code(),
        Some(1),
        "{}",
        report(&override_version)
    );
}

#[test]
fn worktree_hook_rejects_oversized_source_and_data_files() {
    let repo = Repo::new();
    let source = "require('fs').readFileSync('large.txt','utf8'); exports.hooks={};";
    repo.write(".pnpmfile.cjs", source);
    record_hook_checksum(&repo, &sha256_hook(source));
    for path in ["large.txt", ".pnpmfile.cjs"] {
        fs::File::create(repo.0.path().join(path))
            .unwrap()
            .set_len(64 * 1024 * 1024 + 1)
            .unwrap();
        let out = repo.cmd(CLI, &["validate", "--workspace"]);
        assert!(
            !out.status.success() && report(&out).contains("exceeds"),
            "{}",
            report(&out)
        );
    }
}

#[test]
fn workspace_overrides_use_authored_ranges_before_read_package() {
    let repo = Repo::new();
    repo.write(
        "package.json",
        r#"{"packageManager":"pnpm@10.34.9","dependencies":{"left":"^1"}}"#,
    );
    repo.write(
        "pnpm-workspace.yaml",
        "packages: ['apps/*']\noverrides: {other: '$left'}\n",
    );
    let source = "exports.hooks={updateConfig(c){if(c.overrides.other!=='^1')throw Error('unresolved override');return c},readPackage(p){if(p.dependencies.left)p.dependencies.left='1.0.0';return p}}";
    repo.write(".pnpmfile.cjs", source);
    let mut lock = graph(repo.git(&["show", "HEAD:pnpm-lock.yaml"]).as_bytes());
    lock["overrides"] = json!({"other":"^1"});
    lock["pnpmfileChecksum"] = json!(sha256_hook(source));
    lock["importers"]["."] =
        json!({"dependencies":{"left":{"specifier":"1.0.0","version":"1.0.0"}}});
    repo.write("pnpm-lock.yaml", &lock.to_string());
    repo.commit("record the authored override and transformed importers");
    for args in [["validate", "--workspace"], ["repair", "HEAD"]] {
        let result = repo.cmd(CLI, &args);
        assert!(result.status.success(), "{}", report(&result));
    }
}

#[test]
fn hook_checksums_require_an_exported_hooks_object() {
    let repo = Repo::new();
    let original = graph(repo.git(&["show", "HEAD:pnpm-lock.yaml"]).as_bytes());
    for (src, hashed) in [
        ("module.exports={}", false),
        (
            "exports.default={hooks:{readPackage(){throw Error('unregistered')}}}",
            false,
        ),
        ("module.exports={hooks:{}}", true),
    ] {
        repo.write(".pnpmfile.cjs", src);
        for recorded in [false, true] {
            let mut lock = original.clone();
            if recorded {
                lock["pnpmfileChecksum"] = json!(sha256_hook(src));
            }
            repo.write("pnpm-lock.yaml", &lock.to_string());
            let out = repo.cmd(CLI, &["validate", "--workspace"]);
            assert_eq!(
                out.status.code(),
                Some(i32::from(hashed != recorded)),
                "{}",
                report(&out)
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn pnpmfile_aliases_share_module_state_and_register_distinct_paths() {
    let repo = Repo::new();
    repo.write(
        "pnpm-workspace.yaml",
        "packages: ['apps/*']\npnpmfile: [one.cjs, './dir/../one.cjs', two.cjs]\n",
    );
    std::os::unix::fs::symlink("one.cjs", repo.0.path().join("two.cjs")).unwrap();
    for provider in [false, true] {
        let extra = if provider { "importPackage(){}," } else { "" };
        let source = format!(
            "let calls=0;exports.hooks={{{extra}readPackage(p){{if(p.name==='web')calls++;return p}},afterAllResolved(l){{if(calls!==2)throw Error('wrong registrations');return l}}}}"
        );
        repo.write("one.cjs", &source);
        let digest = sha256_hook(&source);
        record_hook_checksum(&repo, &sha256_hook(&format!("{digest},{digest}")));
        repo.commit("configure two logical hook paths");
        for args in [["validate", "--workspace"], ["repair", "HEAD"]] {
            let out = repo.cmd(CLI, &args);
            assert_eq!(out.status.success(), !provider, "{}", report(&out));
            if provider {
                assert!(report(&out).contains("multiple pnpmfiles define importPackage"));
            }
        }
    }
    repo.write(
        "pnpm-workspace.yaml",
        "packages: ['apps/*']\npnpmfile: one.cjs\n",
    );
    let single = "exports.hooks={importPackage(){throw Error('install-only phase')}}";
    repo.write("one.cjs", single);
    record_hook_checksum(&repo, &sha256_hook(single));
    let out = repo.cmd(CLI, &["validate", "--workspace"]);
    assert!(out.status.success(), "{}", report(&out));
}

#[test]
fn bare_subpath_respects_package_exports_before_file_probes() {
    let repo = Repo::new();
    let hook = "if(require('@scope/rules/selector.js')!=='physical')throw Error('wrong file');exports.hooks={}";
    repo.write(".pnpmfile.cjs", hook);
    record_hook_checksum(&repo, &sha256_hook(hook));
    repo.write(
        "node_modules/@scope/rules/selector.js",
        "module.exports='physical'",
    );
    repo.write(
        "node_modules/@scope/rules/public.js",
        "module.exports='public'",
    );
    for has_exports in [false, true] {
        let manifest = if has_exports {
            json!({"exports":{"./selector.js":"./public.js"}})
        } else {
            json!({})
        };
        repo.write(
            "node_modules/@scope/rules/package.json",
            &manifest.to_string(),
        );
        repo.git(&["add", "-f", "node_modules/@scope/rules"]);
        repo.commit("use a bare package subpath");
        for args in [["validate", "--workspace"], ["repair", "HEAD"]] {
            let out = repo.cmd(CLI, &args);
            assert_eq!(out.status.success(), !has_exports, "{}", report(&out));
            if has_exports {
                assert!(report(&out).contains("package exports require Node resolution"));
            }
        }
    }
}

#[cfg(unix)]
#[test]
fn parent_glob_distinguishes_a_linked_member_from_a_linked_ancestor() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let ws = repo.join("ws");
    fs::create_dir_all(&ws).unwrap();
    write_input(
        &ws,
        "package.json",
        r#"{"packageManager":"pnpm@12.15.0","dependencies":{"lib":"workspace:^1"}}"#,
    );
    write_input(
        &ws,
        "pnpm-workspace.yaml",
        "packages: ['../shared/*']\npmOnFail: ignore\n",
    );
    write_input(
        &ws,
        "pnpm-lock.yaml",
        r#"{"lockfileVersion":"9.0","importers":{".":{"dependencies":{"lib":{"specifier":"workspace:^1","version":"link:../shared/lib"}}},"../shared/lib":{}}}"#,
    );
    let shared = repo.join("shared");
    let target = tmp.path().join("storage");
    write_input(
        &target,
        "lib/package.json",
        r#"{"name":"lib","version":"1.0.0"}"#,
    );
    std::os::unix::fs::symlink(&target, &shared).unwrap();
    let validate = || {
        Command::new(CLI)
            .current_dir(&ws)
            .args(["--workspace-root", "..", "validate", "--workspace"])
            .output()
            .unwrap()
    };
    assert!(validate().status.success());
    fs::remove_file(&shared).unwrap();
    fs::create_dir(&shared).unwrap();
    std::os::unix::fs::symlink(target.join("lib"), shared.join("lib")).unwrap();
    let out = validate();
    assert_eq!(out.status.code(), Some(1), "{}", report(&out));
}

#[test]
fn each_read_package_hook_gets_its_own_pnpm_context() {
    let repo = Repo::new();
    let local = r#"let calls=0; exports.hooks={
      readPackage(pkg,c) {
        if (c.globalCache) throw Error('leaked global state')
        if (Boolean(c.localCache)!==(++calls>1 && SHARED)) throw Error('unexpected local context lifetime')
        c.localCache=true
        return pkg
      },
      afterAllResolved(lock,c) {
        if (calls < 2 || c.localCache || c.globalCache) throw Error('incorrect readPackage lifetime')
        return lock
      }}"#;
    repo.write(".npmrc", "global-pnpmfile=global.cjs\n");
    for (version, shared) in [("10.34.9", true), ("12.16.0", false)] {
        let local = local.replace("SHARED", if shared { "true" } else { "false" });
        repo.write(".pnpmfile.cjs", &local);
        record_hook_checksum(&repo, &sha256_hook(&local));
        repo.write(
            "package.json",
            &json!({"private":true,"packageManager":format!("pnpm@{version}")}).to_string(),
        );
        repo.write("global.cjs", &format!("let calls=0;exports.hooks={{readPackage(pkg,c){{if(Boolean(c.globalCache)!==(++calls>1 && {shared})) throw Error('unexpected cache lifetime');c.globalCache=true;return pkg}}}}"));
        repo.commit("declare hook context lifetime");
        let out = repo.cmd(CLI, &["repair", "HEAD"]);
        assert!(out.status.success(), "{version}: {}", report(&out));
    }
}

#[test]
fn typed_helpers_execute_in_the_revision_and_config_spread_preserves_known_options() {
    let repo = Repo::new();
    repo.write(
        "pnpm-workspace.yaml",
        "packages: ['apps/*']\npnpmfile: .pnpmfile.mjs\n",
    );
    let source =
        "import {configure} from './policy.mts'; export const hooks={updateConfig:configure}";
    repo.write(".pnpmfile.mjs", source);
    record_hook_checksum(&repo, &sha256_hook(source));
    let helper = r#"interface Options {dir:string}
      export const configure = (config:Options) => ({...config,
        lockfileDir: process.versions.node && process.arch ? config.dir : 'invalid'})"#;
    repo.write("policy.mts", helper);
    repo.commit("declare typed configuration hook");
    repo.write("policy.mts", "throw Error('working tree helper')");
    let out = repo.cmd(CLI, &["repair", "HEAD"]);
    let has_node = Command::new("node")
        .env_clear()
        .envs(
            ["PATH", "SystemRoot"]
                .into_iter()
                .filter_map(|k| std::env::var_os(k).map(|v| (k, v))),
        )
        .args([
            "--input-type=commonjs",
            "-p",
            "typeof require('node:module').stripTypeScriptTypes",
        ])
        .output()
        .is_ok_and(|p| p.status.success() && p.stdout.trim_ascii_end() == b"function");
    if !has_node {
        assert!(
            !out.status.success() && report(&out).contains("Node"),
            "{}",
            report(&out)
        );
        return;
    }
    assert!(out.status.success(), "{}", report(&out));
    repo.write(
        "policy.mts",
        "export const {configure} = {configure(config:object) { return {...config} }}",
    );
    repo.commit("forward install settings from an object method");
    let method = repo.cmd(CLI, &["repair", "HEAD"]);
    assert!(method.status.success(), "{}", report(&method));
    for unsafe_body in [
        "try {Object.keys(config)} catch {} return config",
        "const keys=Object.keys(config); return {...config, observed:keys.length}",
        "return {...config, observed:Object.keys(config).length}",
        "const copy={...config}; return {...copy, observed:copy.unavailableOption}",
    ] {
        repo.write(
            "policy.mts",
            &format!("export function configure(config:object){{{unsafe_body}}}"),
        );
        repo.commit("inspect incomplete install options");
        let out = repo.cmd(CLI, &["repair", "HEAD"]);
        assert!(
            !out.status.success()
                && out.stdout.is_empty()
                && report(&out).contains("full pnpm installation context"),
            "{}",
            report(&out)
        );
    }
}

#[test]
fn hook_environment_preserves_inherited_properties_and_detects_shadowing() {
    let repo = Repo::new();
    let hook = r#"exports.hooks = {updateConfig(config) {
      if (process.env.toString() !== '[object Object]' || !('toString' in process.env) ||
          process.env.hasOwnProperty('toString') || !process.env.hasOwnProperty('CI')) {
        throw Error('unexpected environment properties')
      }
      return config
    }}"#;
    repo.write(".pnpmfile.cjs", hook);
    record_hook_checksum(&repo, &sha256_hook(hook));
    repo.commit("declare configuration hook");
    let mut command = Command::new(CLI);
    command
        .current_dir(repo.0.path())
        .args(["repair", "HEAD"])
        .env("CI", "1")
        .env_remove("hasOwnProperty")
        .env_remove("toString");
    let valid = command.output().unwrap();
    assert!(valid.status.success(), "{}", report(&valid));
    let shadowed = command.env("toString", "shadowed").output().unwrap();
    assert!(
        !shadowed.status.success()
            && shadowed.stdout.is_empty()
            && report(&shadowed).contains("external environment variable toString"),
        "{}",
        report(&shadowed)
    );
}

#[test]
fn caught_environment_access_cannot_supply_hook_configuration() {
    let repo = Repo::new();
    for (read, reason) in [
        ("process.env.LOCKSMITH_TEST_RULE", "LOCKSMITH_TEST_RULE"),
        (
            "'LOCKSMITH_TEST_RULE' in process.env",
            "LOCKSMITH_TEST_RULE",
        ),
        (
            "Object.hasOwn(process.env, 'LOCKSMITH_TEST_RULE')",
            "LOCKSMITH_TEST_RULE",
        ),
        ("Object.keys(process.env)", "full environment"),
    ] {
        let hook =
            format!("exports.hooks={{updateConfig(c){{try {{ {read} }} catch {{}} return c}}}}");
        repo.write(".pnpmfile.cjs", &hook);
        record_hook_checksum(&repo, &sha256_hook(&hook));
        repo.commit("declare configuration hook");
        let out = Command::new(CLI)
            .current_dir(repo.0.path())
            .env("LOCKSMITH_TEST_RULE", "1")
            .args(["repair", "HEAD"])
            .output()
            .unwrap();
        assert!(
            !out.status.success() && out.stdout.is_empty() && report(&out).contains(reason),
            "{read}: {}",
            report(&out)
        );
    }
}
