use super::*;

#[test]
fn a_shallow_revision_rejects_parent_selectors_even_if_parent_objects_are_present() {
    let repo = Repo::new();
    let parent = repo.git(&["rev-parse", "HEAD"]);
    repo.git(&["commit", "--allow-empty", "-m", "shallow tip"]);
    let head = repo.git(&["rev-parse", "HEAD"]);
    repo.write(".git/shallow", &head);
    // The object is available but hidden from ancestry traversal by Git.
    repo.git(&["cat-file", "-e", parent.trim()]);
    let native = repo.cmd("git", &["rev-parse", "--verify", "HEAD^^{commit}"]);
    assert!(!native.status.success(), "{}", report(&native));

    let ok = repo.cmd(CLI, &["repair", "HEAD"]);
    assert!(ok.status.success(), "{}", report(&ok));
    let hidden = repo.cmd(CLI, &["repair", "HEAD^"]);
    assert!(
        !hidden.status.success() && hidden.stdout.is_empty(),
        "{}",
        report(&hidden)
    );
    assert!(
        report(&hidden).contains("git exited"),
        "{}",
        report(&hidden)
    );
}

#[test]
fn repair_uses_grafted_parents_instead_of_raw_commit_headers() {
    for alternate_file in [false, true] {
        let repo = Repo::new();
        let root = repo.0.path();
        let parent = repo.git(&["rev-parse", "HEAD"]);
        let healthy = repo.git(&["show", "HEAD:pnpm-lock.yaml"]);
        repo.write("pnpm-lock.yaml", "unusable raw parent");
        repo.commit("raw parent");
        let raw_parent = repo.git(&["rev-parse", "HEAD"]);
        let mut damaged = graph(healthy.as_bytes());
        damaged["snapshots"]
            .as_object_mut()
            .unwrap()
            .remove("left@1.0.0")
            .unwrap();
        repo.write("pnpm-lock.yaml", &damaged.to_string());
        repo.commit("tip requiring parent evidence");
        let tip = repo.git(&["rev-parse", "HEAD"]);
        let grafts = if alternate_file {
            root.join("custom-grafts")
        } else {
            root.join(".git/info/grafts")
        };
        fs::write(&grafts, format!("{} {}\n", tip.trim(), parent.trim())).unwrap();
        let run = |exe: &str, args: &[&str]| {
            let mut cmd = Command::new(exe);
            cmd.current_dir(root)
                .args(args)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env_remove("GIT_GRAFT_FILE");
            if alternate_file {
                cmd.env("GIT_GRAFT_FILE", &grafts);
            }
            cmd.output().unwrap()
        };
        let native = run("git", &["rev-list", "--parents", "-1", "HEAD"]);
        assert!(native.status.success(), "{}", report(&native));
        assert_eq!(
            String::from_utf8_lossy(&native.stdout).trim(),
            format!("{} {}", tip.trim(), parent.trim())
        );
        // A parent selector must also follow the graft rather than the raw
        // parent, even before the raw parent becomes unavailable.
        let selected = run(CLI, &["repair", "HEAD^"]);
        assert!(selected.status.success(), "{}", report(&selected));
        assert_eq!(graph(&selected.stdout), graph(healthy.as_bytes()));
        let (prefix, rest) = raw_parent.trim().split_at(2);
        fs::remove_file(root.join(".git/objects").join(prefix).join(rest)).unwrap();
        let repaired = run(CLI, &["repair", "HEAD"]);
        assert!(repaired.status.success(), "{}", report(&repaired));
        assert_eq!(graph(&repaired.stdout), graph(healthy.as_bytes()));
    }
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
fn compact_parents_without_a_bootstrap_use_the_workspace_runner() {
    let repo = Repo::new();
    let root =
        json!({"packageManager":"pnpm@12.29.0","dependencies":{"lib":"catalog:","leaf":"1.0.0"}});
    let member = json!({"name":"lib","version":"1.0.0"});
    let settings = json!({"packages":["lib"],"pmOnFail":"ignore","linkWorkspacePackages":true,
        "catalog":{"lib":"^1"},"lockfile":{"format":"v13"}});
    let mut project = json!({"lockfileVersion":"13.0","settings":{
        "autoDedupe":false,"autoInstallPeers":true,"dedupeInjectedDeps":true,
        "dedupePeerDependents":true,"excludeLinksFromLockfile":false,"linkWorkspacePackages":true,
        "catalogs":{"default":{"lib":"^1"}}
    },"projects":{".":{"dependencies":{"lib":{"specifier":"catalog:","version":"link:lib"},"leaf":"1.0.0"}},"lib":{}},
        "packages":{"leaf@1.0.0":{"integrity":"sha512-leaf"}}});
    let parent = project.to_string();
    repo.write("package.json", &root.to_string());
    repo.write("lib/package.json", &member.to_string());
    repo.write("pnpm-workspace.yaml", &settings.to_string());
    repo.write("pnpm-lock.yaml", &parent);
    repo.commit("link catalog through the local package");
    project["packages"] = json!({});
    repo.write("pnpm-lock.yaml", &project.to_string());
    repo.commit("lose the registry package");
    repo.write("parent.yaml", &parent);
    repo.write("context.json", &json!({
        "target":"ours", "manifests":{".":root, "lib":member}, "configuration":settings,
        "configurations":[settings,settings,settings], "parents":[{"yaml":parent,"configuration":settings}]
    }).to_string());
    let version = "12.29.0".parse().unwrap();
    let expected = Lockfile::parse_for_pnpm(parent, Some(&version)).unwrap();
    for args in [
        &["repair"][..],
        &["repair", "pnpm-lock.yaml", "--context", "context.json"],
        &[
            "merge",
            "parent.yaml",
            "parent.yaml",
            "parent.yaml",
            "--context",
            "context.json",
        ],
    ] {
        let output = repo.cmd(CLI, args);
        assert!(output.status.success(), "{args:?}: {}", report(&output));
        let recovered =
            Lockfile::parse_for_pnpm(String::from_utf8(output.stdout).unwrap(), Some(&version))
                .unwrap();
        assert!(expected.documents_equal(&recovered), "{args:?}");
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
fn standalone_repair_checks_the_requested_runner_and_needs_a_duplicate_snapshot_witness() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let source = "lockfileVersion: '9.0'\nimporters:\n  .:\n    dependencies:\n      app: {specifier: 1.0.0, version: 1.0.0}\npackages:\n  app@1.0.0: {resolution: {}}\nsnapshots:\n  app@1.0.0: {dependencies: {leaf: 1.0.0}}\n  app@1.0.0: {dependencies: {leaf: 2.0.0}}\n";
    write_input(root, "candidate.yaml", source);
    for (manager, code, issue) in [
        ("pnpm@^12", 2, "exact pnpm@version"),
        ("pnpm@12.30.1", 1, "app@1.0.0"),
    ] {
        write_input(
            root,
            "context.json",
            json!({"manifests":{".":{"dependencies":{"app":"1.0.0"}}},"configuration":{"packageManager":manager}}),
        );
        let result = Command::new(CLI)
            .current_dir(root)
            .args(["repair", "candidate.yaml", "--context", "context.json"])
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(code), "{}", report(&result));
        assert!(result.stdout.is_empty());
        assert!(report(&result).contains(issue), "{}", report(&result));
        assert_eq!(
            fs::read_to_string(root.join("candidate.yaml")).unwrap(),
            source
        );
    }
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

fn non_member_directory_fixture() -> (Repo, Value, Value) {
    let repo = Repo::new();
    let root = json!({"packageManager":"pnpm@12.29.0","dependencies":{"lib":"workspace:*"},
        "dependenciesMeta":{"lib":{"injected":true}}});
    let lib = json!({"name":"lib","version":"1.0.0","dependencies":{"a":"^1"},
        "dependenciesMeta":{"a":{"injected":true}}});
    let cfg = json!({"packages":["lib"],"pmOnFail":"ignore","dedupeInjectedDeps":false,"lockfile":{"format":"v13"}});
    let doc = json!({"lockfileVersion":"13.0","settings":{"autoDedupe":false,"autoInstallPeers":true,
        "dedupeInjectedDeps":false,"dedupePeerDependents":true,"excludeLinksFromLockfile":false,"linkWorkspacePackages":false},
        "projects":{".":{"dependencies":root["dependencies"],"dependenciesMeta":root["dependenciesMeta"]},
            "lib":{"dependencies":{"a":{"specifier":"^1","version":"1.0.0","injected":true}}}},
        "packages":{"lib@file:lib":{"dependencies":{"a":{"specifier":"^1","version":"file:vendor","injected":true}}},
            "a@file:vendor":{"dependencies":{}},"a@1.0.0":{"integrity":"sha512-a"}}});
    repo.write("package.json", &root.to_string());
    repo.write("lib/package.json", &lib.to_string());
    repo.write("pnpm-workspace.yaml", &cfg.to_string());
    repo.write("pnpm-lock.yaml", &doc.to_string());
    repo.write("vendor/package.json", r#"{"name":"a","version":"1.0.0"}"#);
    let context = json!({"target":"ours","configuration":cfg,"configurations":[cfg,cfg,cfg],
        "manifests":{".":root,"lib":lib}});
    repo.write("context.json", &context.to_string());
    (repo, doc, context)
}

#[test]
fn non_member_directory_pins_use_the_requested_revision_or_standalone_tree() {
    let (repo, doc, _) = non_member_directory_fixture();
    repo.commit("local pin is compatible");
    let run = |args: &[&str], expected: &str| {
        let result = repo.cmd(CLI, args);
        assert!(result.status.success(), "{}", report(&result));
        assert_eq!(
            graph(&result.stdout)["snapshots"]["lib@file:lib"]["dependencies"]["a"],
            expected
        );
    };
    let lock = "pnpm-lock.yaml";
    let merge = ["merge", lock, lock, lock, "--context", "context.json"];
    run(&merge, "file:vendor");
    repo.write("vendor/package.json", r#"{"name":"a","version":"2.0.0"}"#);
    run(&["repair", "HEAD"], "file:vendor");
    run(&["repair", lock, "--context", "context.json"], "1.0.0");
    run(&merge, "1.0.0");
    let vendor = repo.0.path().join("vendor");
    fs::remove_file(vendor.join("package.json")).unwrap();
    let invalid = repo.cmd(CLI, &merge);
    assert!(
        !invalid.status.success() && invalid.stdout.is_empty(),
        "{}",
        report(&invalid)
    );
    fs::remove_dir(&vendor).unwrap();
    run(&merge, "file:vendor");
    let outside = tempfile::tempdir_in(repo.0.path().parent().unwrap()).unwrap();
    let outside_pin = format!(
        "file:../{}/missing",
        outside.path().file_name().unwrap().to_str().unwrap()
    );
    repo.write(lock, &doc.to_string().replace("file:vendor", &outside_pin));
    let outside_missing = repo.cmd(CLI, &merge);
    assert!(
        !outside_missing.status.success() && outside_missing.stdout.is_empty(),
        "{}",
        report(&outside_missing)
    );
    let nested = doc.to_string().replace("file:vendor", "file:vendor/child");
    repo.write(lock, &nested);
    fs::create_dir(&vendor).unwrap();
    run(&merge, "file:vendor/child");
    fs::remove_dir(&vendor).unwrap();
    repo.write(lock, &doc.to_string());
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        write_input(
            outside.path(),
            "package.json",
            json!({"name":"a","version":"1.0.0"}),
        );
        fs::create_dir(&vendor).unwrap();
        symlink(
            outside.path().join("package.json"),
            vendor.join("package.json"),
        )
        .unwrap();
        assert!(!repo.cmd(CLI, &merge).status.success());
        fs::remove_file(vendor.join("package.json")).unwrap();
        fs::remove_dir(&vendor).unwrap();
        symlink(outside.path(), &vendor).unwrap();
        assert!(!repo.cmd(CLI, &merge).status.success());
        fs::remove_file(outside.path().join("package.json")).unwrap();
        repo.write("inside.json", r#"{"name":"a","version":"1.0.0"}"#);
        symlink(
            repo.0.path().join("inside.json"),
            outside.path().join("package.json"),
        )
        .unwrap();
        assert!(!repo.cmd(CLI, &merge).status.success());
        repo.write(lock, &nested);
        assert!(!repo.cmd(CLI, &merge).status.success());
        repo.write(lock, &doc.to_string());
        fs::remove_file(&vendor).unwrap();
        symlink("vendor", &vendor).unwrap();
        assert!(!repo.cmd(CLI, &merge).status.success());
        repo.write(lock, &nested);
        assert!(!repo.cmd(CLI, &merge).status.success());
    }
}

#[test]
fn explicit_git_repair_replays_members_before_transforming_a_linked_package() {
    let (repo, mut doc, mut context) = non_member_directory_fixture();
    let hook = "let rootSeen=false;exports.hooks={readPackage(p){if(p.rejectReplay)throw Error('raw workspace member rejected');if(p.packageManager){if(rootSeen)throw Error('root replayed twice');rootSeen=true}if(p.name==='a')p.version=rootSeen?'1.0.0':'2.0.0';return p}}";
    let digest = sha256_hook(hook);
    doc["settings"]["pnpmfileChecksum"] = json!(digest);
    context["configuration"]["pnpmfileChecksum"] = json!(digest);
    repo.write("pnpm-lock.yaml", &doc.to_string());
    repo.write("context.json", &context.to_string());
    repo.write(".pnpmfile.cjs", hook);
    repo.commit("record root and linked package hook inputs");
    for args in [
        vec!["repair", "HEAD"],
        vec!["repair", "HEAD", "--context", "context.json"],
    ] {
        let out = repo.cmd(CLI, &args);
        assert!(out.status.success(), "{}", report(&out));
        assert_eq!(
            graph(&out.stdout)["snapshots"]["lib@file:lib"]["dependencies"]["a"],
            "file:vendor"
        );
    }
    let mut raw = context["manifests"]["."].clone();
    raw["rejectReplay"] = json!(true);
    repo.write("package.json", &raw.to_string());
    repo.commit("hook rejects a raw member during replay");
    let out = repo.cmd(CLI, &["repair", "HEAD", "--context", "context.json"]);
    assert!(
        !out.status.success()
            && out.stdout.is_empty()
            && report(&out).contains("raw workspace member rejected"),
        "{}",
        report(&out)
    );
}

#[test]
fn linked_manifest_formats_have_the_same_priority_on_disk_and_in_git() {
    let (repo, _, _) = non_member_directory_fixture();
    let vendor = repo.0.path().join("vendor");
    let check = |expected: Option<&str>| {
        for args in [
            &["repair", "HEAD"][..],
            &["repair", "pnpm-lock.yaml", "--context", "context.json"][..],
        ] {
            let out = repo.cmd(CLI, args);
            if let Some(pin) = expected {
                assert!(out.status.success(), "{}", report(&out));
                assert_eq!(
                    graph(&out.stdout)["snapshots"]["lib@file:lib"]["dependencies"]["a"],
                    pin
                );
            } else {
                assert!(
                    !out.status.success() && out.stdout.is_empty(),
                    "{}",
                    report(&out)
                );
            }
        }
    };
    fs::remove_file(vendor.join("package.json")).unwrap();
    repo.write("vendor/index.js", "module.exports = 1");
    repo.commit("existing linked directory without a manifest");
    check(None);
    repo.write("vendor/package.yaml", "name: a\nversion: 1.0.0\n");
    repo.commit("linked package has a YAML manifest");
    check(Some("file:vendor"));
    repo.write("vendor/package.json5", "{name:'a',version:'2.0.0',}");
    repo.commit("JSON5 takes priority over YAML");
    check(Some("1.0.0"));
    repo.write("vendor/package.json", "{");
    repo.commit("malformed higher priority manifest");
    check(None);
    #[cfg(unix)]
    {
        fs::remove_file(vendor.join("package.json")).unwrap();
        std::os::unix::fs::symlink("missing.json", vendor.join("package.json")).unwrap();
        repo.commit("dangling higher priority manifest");
        check(None);
    }
}
