use super::*;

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
    r.write("unused.patch", "modified after installation\n");
    let stale = r.cmd(CLI, &["converge", "HEAD"]);
    assert!(!stale.status.success(), "{}", report(&stale));
    assert!(report(&stale).contains("patch"), "{}", report(&stale));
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
fn a_runner_registry_source_change_requires_the_same_effective_endpoint() {
    for (project, workspace, expected_error) in [
        (
            "https://registry.example.test:443/a/",
            "https://REGISTRY.example.test/a",
            None,
        ),
        (
            "https://registry.example.test/a",
            "https://registry.example.test/b",
            Some("changed workspace setting registry"),
        ),
        (
            "https://registry.example.test/?query=1",
            "https://registry.example.test/",
            Some("expected an HTTP(S) registry URL"),
        ),
    ] {
        let repo = Repo::new();
        repo.write(
            "pnpm-workspace.yaml",
            &format!("packages: []\npmOnFail: ignore\nregistry: {workspace}\n"),
        );
        repo.write(".npmrc", &format!("registry={project}\n"));
        repo.write(
            "pnpm-lock.yaml",
            r#"{"lockfileVersion":"9.0","importers":{".":{}}}"#,
        );
        repo.write("package.json", r#"{"packageManager":"pnpm@11.9.0"}"#);
        repo.commit("track the legacy effective registry");
        repo.write("package.json", r#"{"packageManager":"pnpm@11.10.0"}"#);
        let out = registry_command(repo.0.path())
            .args(["converge", "HEAD"])
            .output()
            .unwrap();
        assert_eq!(
            out.status.success(),
            expected_error.is_none(),
            "{}",
            report(&out)
        );
        if let Some(error) = expected_error {
            assert!(report(&out).contains(error), "{}", report(&out));
        }
    }
}

#[test]
fn converge_ignores_only_the_runner_supplied_hook_environment() {
    for edit in [
        "",
        "if (config.pmOnFail === 'warn') config.extraEnv = {EXTRA:'changed'}",
        "if (config.pmOnFail === 'warn') config.extraEnv = {npm_command:'install'}",
        "if (config.pmOnFail === 'warn') config.extraEnv.npm_command = 'install'",
        "if (config.pmOnFail === 'warn') { delete config.extraEnv.npm_command; config.extraEnv.npm_command = 'install' }",
    ] {
        let repo = Repo::new();
        repo.write(
            "pnpm-workspace.yaml",
            "packages: []\npmOnFail: ignore\nextraEnv: {EXTRA: declared}\n",
        );
        let source =
            format!("exports.hooks = {{ updateConfig(config) {{ {edit}; return config }} }}");
        repo.write(".pnpmfile.cjs", &source);
        let sum = sha256_hook(&source);
        repo.write(
            "package.json",
            r#"{"private":true,"packageManager":"pnpm@11.28.12"}"#,
        );
        let base = json!({"lockfileVersion":"9.0","settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
            "pnpmfileChecksum":sum,"importers":{".":{}}});
        repo.write("pnpm-lock.yaml", &base.to_string());
        repo.commit("use a pnpmfile during installation");
        repo.write(
            "package.json",
            r#"{"private":true,"packageManager":"pnpm@13.0.0-alpha.0"}"#,
        );
        if !edit.is_empty() {
            repo.write(
                "pnpm-workspace.yaml",
                "packages: []\npmOnFail: warn\nextraEnv: {EXTRA: declared}\n",
            );
        }
        let installed = json!({"lockfileVersion":"13.0",
            "settings":{"addMissingPeerTypes":true,"autoDedupe":true,"autoInstallPeers":true,"dedupeInjectedDeps":true,
                "excludeLinksFromLockfile":false,"linkWorkspacePackages":false,"pnpmfileChecksum":sum},
            "projects":{".":{}}});
        repo.write("pnpm-lock.yaml", &installed.to_string());
        let out = repo.cmd(CLI, &["converge", "HEAD"]);
        if edit.is_empty() {
            assert!(out.status.success(), "{}", report(&out));
        } else {
            assert!(!out.status.success());
            assert!(report(&out).contains("extraEnv"), "{}", report(&out));
        }
    }
}
