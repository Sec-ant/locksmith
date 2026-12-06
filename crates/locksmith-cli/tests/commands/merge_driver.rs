use super::*;

#[test]
fn normal_merge_collects_the_cleanly_merged_manifest() {
    let r = Repo::new();
    r.branches(|_, _| {});
    let merge = r.cmd("git", &["merge", "--no-edit", "topic"]);
    assert!(merge.status.success(), "{}", report(&merge));
    assert_both(graph(r.git(&["show", "HEAD:pnpm-lock.yaml"]).as_bytes()));
}

#[test]
fn configured_driver_merges_a_workspace_whose_path_starts_with_a_dash() {
    let repo = Repo::new();
    let mirror_workspace = |repo: &Repo| {
        for file in [
            "package.json",
            "pnpm-workspace.yaml",
            "apps/web/package.json",
            "pnpm-lock.yaml",
        ] {
            let contents = fs::read_to_string(repo.0.path().join(file)).unwrap();
            repo.write(&format!("-client/{file}"), &contents);
        }
    };
    mirror_workspace(&repo);
    repo.write(".gitattributes", "pnpm-lock.yaml merge=locksmith\n");
    repo.commit("add nested workspace");
    repo.git(&["branch", "-f", "topic", "HEAD"]);
    let setup = repo.cmd(CLI, &["driver", "setup", "--apply", "--bin", CLI]);
    assert!(setup.status.success(), "{}", report(&setup));
    repo.branches(|repo, _| mirror_workspace(repo));
    let merge = repo.cmd("git", &["merge", "--no-edit", "topic"]);
    assert!(merge.status.success(), "{}", report(&merge));
    assert_both(graph(
        repo.git(&["show", "HEAD:-client/pnpm-lock.yaml"])
            .as_bytes(),
    ));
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
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../locksmith/tests/fixtures/concurrent-additions");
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
fn driver_prefers_mainline_ancestor_pins_when_neither_side_is_the_tip() {
    let repo = Repo::new();
    pin_right(&repo, "1.1.0");
    repo.commit("mainline pin");
    repo.git(&["branch", "mainline-ancestor"]);
    repo.git(&["commit", "--allow-empty", "-m", "advance mainline"]);
    repo.git(&["config", "locksmith.mainline", "refs/heads/main"]);
    repo.git(&["switch", "topic"]);
    pin_right(&repo, "1.2.0");
    repo.commit("topic pin");
    repo.git(&["merge", "--no-commit", "mainline-ancestor"]);
    let lock = graph(repo.git(&["show", ":pnpm-lock.yaml"]).as_bytes());
    assert_eq!(
        lock["importers"]["apps/web"]["devDependencies"]["right"]["version"],
        "1.1.0"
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
