use super::*;

#[test]
fn convergence_recovers_an_original_range_only_when_it_can_reuse_a_baseline_pin() {
    check_convergence_range(None, false);
    check_convergence_range(
        Some("exports.hooks={afterAllResolved(lock){return lock}}"),
        false,
    );
    check_convergence_range(
        Some(
            "exports.hooks={readPackage(p){if(p.name==='parent' && p.version==='2.0.0') p.dependencies.child='^1'; if(p.name==='child' && process.env.NODE_ENV==='changed') p.dependencies.extra='1.0.0'; return p}}",
        ),
        true,
    );
}

fn check_convergence_range(hook: Option<&str>, reads_packages: bool) {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let registry = Registry::serve(BTreeMap::from([
        ("child", json!({"name":"child","versions":{"1.0.0":{}}})),
        (
            "parent",
            json!({"name":"parent","versions":{"2.0.0":{"dependencies":{"child":if reads_packages {"1.1.0"} else {"^1"}}},"3.0.0":{"dependencies":{"child":"1.1.0"}}}}),
        ),
    ]));
    fs::write(
        root.join(".npmrc"),
        format!("registry={}/local/\n", registry.base),
    )
    .unwrap();
    if let Some(hook) = hook {
        fs::write(root.join(".pnpmfile.cjs"), hook).unwrap();
    }
    let graph = |parent: &str, child: &str| {
        let mut doc = json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{"parent":{"specifier":parent,"version":parent}}}},"packages":{format!("parent@{parent}"):{"resolution":{"integrity":INTEGRITY}},format!("child@{child}"):{"resolution":{"integrity":INTEGRITY}}},"snapshots":{format!("parent@{parent}"):{"dependencies":{"child":child}},format!("child@{child}"): {}}});
        for (name, version) in [("parent", parent), ("child", child)] {
            doc["packages"][format!("{name}@{version}")]["resolution"]["tarball"] =
                json!(format!("{}/artifacts/{name}-{version}.tgz", registry.base));
        }
        if let Some(hook) = hook {
            use base64::Engine;
            use sha2::{Digest, Sha256};
            doc["pnpmfileChecksum"] = json!(format!(
                "sha256-{}",
                base64::engine::general_purpose::STANDARD.encode(Sha256::digest(hook))
            ));
        }
        doc
    };
    write(
        root,
        "package.json",
        &json!({"packageManager":"pnpm@10.33.2","dependencies":{"parent":"1.0.0"}}),
    );
    write(root, "pnpm-lock.yaml", &graph("1.0.0", "1.0.0"));
    for args in [
        vec!["init", "-q"],
        vec!["add", "."],
        vec![
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.org",
            "commit",
            "-qm",
            "baseline",
        ],
    ] {
        assert!(run(root, "git", &args).status.success());
    }
    write(
        root,
        "package.json",
        &json!({"packageManager":"pnpm@10.33.2","dependencies":{"parent":"2.0.0"}}),
    );
    write(root, "pnpm-lock.yaml", &graph("2.0.0", "1.1.0"));
    let local = output(run(root, CLI, &["converge", "HEAD"]));
    assert_eq!(
        local["snapshots"]["parent@2.0.0"]["dependencies"]["child"],
        "1.1.0"
    );
    let online = output(run(root, CLI, &["converge", "HEAD", "--allow-network"]));
    assert_eq!(
        online["snapshots"]["parent@2.0.0"]["dependencies"]["child"],
        "1.0.0"
    );
    assert!(online["snapshots"].get("child@1.1.0").is_none());
    assert!(!root.join("node_modules").exists());
    if reads_packages {
        let denied = command(root, CLI)
            .args(["converge", "HEAD", "--allow-network"])
            .env("NODE_ENV", "changed")
            .output()
            .unwrap();
        assert!(
            !denied.status.success()
                && denied.stdout.is_empty()
                && String::from_utf8_lossy(&denied.stderr).contains("child@1.0.0")
        );
    }
    for (release, missing) in [("3.0.0", false), ("4.0.0", true)] {
        write(
            root,
            "package.json",
            &json!({"packageManager":"pnpm@10.33.2","dependencies":{"parent":release}}),
        );
        write(root, "pnpm-lock.yaml", &graph(release, "1.1.0"));
        let result = run(root, CLI, &["converge", "HEAD", "--allow-network"]);
        assert_eq!(
            String::from_utf8_lossy(&result.stderr).contains("publication manifest unavailable"),
            missing
        );
        let doc = output(result);
        assert_eq!(
            doc["snapshots"][format!("parent@{release}")]["dependencies"]["child"],
            "1.1.0"
        );
    }
    let requests = registry.finish();
    assert!(requests.iter().all(|r| r.accept.as_deref()
        == Some(if reads_packages {
            "application/json"
        } else {
            "application/vnd.npm.install-v1+json, application/json"
        })));
    assert_eq!(requests.len(), if reads_packages { 6 } else { 3 });
    assert!(requests.iter().all(|request| request.auth.is_none()
        && (request.path == "/local/parent" || reads_packages && request.path == "/local/child")));
    assert_eq!(
        requests.iter().any(|r| r.path == "/local/child"),
        reads_packages
    );
}

#[test]
fn repair_resolves_missing_catalog_entries_in_lowest_direct_mode() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let registry = Registry::serve(BTreeMap::from([(
        "dep",
        json!({"name": "dep", "dist-tags": {"latest": "1.2.0"}, "versions": {"1.0.0": {}, "1.2.0": {}}}),
    )]));
    write(
        root,
        "package.json",
        &json!({"packageManager": "pnpm@10.34.9", "dependencies": {"dep": "catalog:"}}),
    );
    fs::write(root.join(".npmrc"), format!("registry={}\n", registry.base)).unwrap();
    write(
        root,
        "pnpm-workspace.yaml",
        &json!({
            "catalog": {"dep": "^1"},
            "minimumReleaseAge": 0,
            "resolutionMode": "lowest-direct"
        }),
    );
    write(
        root,
        "pnpm-lock.yaml",
        &json!({"lockfileVersion": "9.0", "importers": {".": {}}}),
    );
    for args in [
        vec!["init", "-q"],
        vec!["add", "."],
        vec![
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.org",
            "commit",
            "-qm",
            "base",
        ],
    ] {
        assert!(run(root, "git", &args).status.success());
    }

    let result = run(root, CLI, &["repair", "HEAD", "--allow-network"]);
    assert_eq!(registry.finish().len(), 1);
    let graph = output(result);
    assert_eq!(
        graph["catalogs"]["default"]["dep"],
        json!({"specifier": "^1", "version": "1.0.0"})
    );
    assert_eq!(
        graph["importers"]["."]["dependencies"]["dep"],
        json!({"specifier": "catalog:", "version": "1.0.0"})
    );
}

#[test]
fn repair_fetches_the_locked_manifest_under_time_based_resolution() {
    use base64::Engine;
    use sha2::{Digest, Sha256};

    let dir = tempdir().unwrap();
    let root = dir.path();
    let registry = Registry::serve(BTreeMap::from([(
        "widget",
        json!({"name":"widget","dist-tags":{"latest":"1.9.0"},"versions":{"1.0.0":{},"1.9.0":{}}}),
    )]));
    let hook =
        "exports.hooks={readPackage(p){if(p.name==='widget')p.dependencies={child:'1'};return p}}";
    let checksum = base64::engine::general_purpose::STANDARD.encode(Sha256::digest(hook));
    fs::write(root.join(".pnpmfile.cjs"), hook).unwrap();
    write(
        root,
        "package.json",
        &json!({"packageManager":"pnpm@10.34.9","dependencies":{"widget":"^1"}}),
    );
    fs::write(root.join(".npmrc"), format!("registry={}\n", registry.base)).unwrap();
    write(
        root,
        "pnpm-workspace.yaml",
        &json!({"resolutionMode":"time-based"}),
    );
    write(
        root,
        "pnpm-lock.yaml",
        &json!({"lockfileVersion":"9.0","pnpmfileChecksum":format!("sha256-{checksum}"),
        "importers":{".":{"dependencies":{"widget":{"specifier":"^1","version":"1.0.0"}}}},
        "packages":{"child@1.0.0":{"resolution":{}}},"snapshots":{"child@1.0.0":{}}}),
    );
    let git = |args: &[&str]| assert!(run(root, "git", args).status.success());
    git(&["init", "-q"]);
    git(&["config", "user.name", "test"]);
    git(&["config", "user.email", "test@example.org"]);
    git(&["add", "."]);
    git(&["commit", "-qm", "locked release"]);
    let lock = output(run(root, CLI, &["repair", "HEAD", "--allow-network"]));
    assert_eq!(
        lock["importers"]["."]["dependencies"]["widget"]["version"],
        "1.0.0"
    );
    assert_eq!(
        lock["snapshots"]["widget@1.0.0"]["dependencies"],
        json!({"child":"1.0.0"})
    );
    // Only the snapshot is lost. The existing package still identifies the artifact.
    let mut damaged = lock.clone();
    damaged["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("widget@1.0.0");
    // The parent has a snapshot, but for a different artifact of the same version.
    let mut other = lock.clone();
    other["packages"]["widget@1.0.0"]["resolution"]["integrity"] = json!("sha512-other");
    other["snapshots"]["widget@1.0.0"] = json!({});
    write(root, "pnpm-lock.yaml", &other);
    git(&["commit", "-qam", "other artifact"]);
    for mismatch in [false, true] {
        if mismatch {
            damaged["packages"]["widget@1.0.0"]["engines"] = json!({"node":"<10"});
        }
        write(root, "pnpm-lock.yaml", &damaged);
        git(&["commit", "-qam", "missing snapshot"]);
        let out = run(root, CLI, &["repair", "HEAD", "--allow-network"]);
        if mismatch {
            assert!(!out.status.success());
            assert!(out.stdout.is_empty());
            assert!(String::from_utf8_lossy(&out.stderr).contains("published manifest differs"));
        } else {
            assert_eq!(output(out), lock);
        }
    }
    let requests = registry.finish();
    assert_eq!(
        requests.iter().map(|r| r.path.as_str()).collect::<Vec<_>>(),
        ["/widget"; 3]
    );
}

// Compare the declared and locked importer pins, and every ordinary or optional
// snapshot edge. Map keys identify the source record and the dependency that differs.
fn dependency_edges(doc: &Value) -> BTreeMap<(&str, &str, &str, &str), &Value> {
    let mut edges = BTreeMap::new();
    for section in ["importers", "snapshots"] {
        for (source, record) in doc[section].as_object().into_iter().flatten() {
            for group in ["dependencies", "devDependencies", "optionalDependencies"] {
                for (name, pin) in record[group].as_object().into_iter().flatten() {
                    edges.insert((section, source.as_str(), group, name.as_str()), pin);
                }
            }
        }
    }
    edges
}

#[test]
#[ignore = "requires the native pnpm executable (just test-pnpm)"]
fn repair_matches_native_pnpm_workspace_and_publication_hook_edges() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let pnpm = std::env::var("PNPM_BIN").expect("set PNPM_BIN to the executable to test");
    let runner = run(root, &pnpm, &["--version"]);
    assert!(
        runner.status.success(),
        "{}",
        String::from_utf8_lossy(&runner.stderr)
    );
    let version = String::from_utf8(runner.stdout).unwrap();
    let registry = Registry::serve(BTreeMap::from([
        (
            "widget",
            json!({"name":"widget","dist-tags":{"latest":"1.0.0"},"versions":{"1.0.0":{"dependencies":{"unused":"1.0.0"}}}}),
        ),
        (
            "child",
            json!({"name":"child","dist-tags":{"latest":"1.0.0"},"versions":{"1.0.0":{}}}),
        ),
    ]));
    let manifest = json!({"name":"app","packageManager":format!("pnpm@{}",version.trim())});
    let mut settings = json!({"packages":[],"registry":registry.base,"minimumReleaseAge":0,"pnpmfile":".pnpmfile.cjs","pmOnFail":"ignore"});
    write(root, "package.json", &manifest);
    fs::write(root.join(".npmrc"), format!("registry={}\n", registry.base)).unwrap();
    write(root, "pnpm-workspace.yaml", &settings);
    write(
        root,
        "policy.json",
        &json!({"workspace":{"widget":"1.0.0"},"publication":{"child":"1.0.0"}}),
    );
    fs::write(
        root.join(".pnpmfile.cjs"),
        r#"const policy = require('./policy.json');
exports.hooks = {readPackage(pkg) {
  if (pkg.name === 'app') pkg.dependencies = policy.workspace;
  if (pkg.name === 'widget') pkg.dependencies = policy.publication;
  return pkg;
}};"#,
    )
    .unwrap();
    let install = run(
        root,
        &pnpm,
        &[
            "install",
            "--lockfile-only",
            "--ignore-scripts",
            "--config.manage-package-manager-versions=false",
            &format!("--registry={}", registry.base),
        ],
    );
    assert!(
        install.status.success(),
        "{}{}",
        String::from_utf8_lossy(&install.stdout),
        String::from_utf8_lossy(&install.stderr)
    );
    let original =
        locksmith::Lockfile::try_from(fs::read_to_string(root.join("pnpm-lock.yaml")).unwrap())
            .unwrap();
    let native = original.project().unwrap();
    let expected = dependency_edges(native);
    let child_edge = ("snapshots", "widget@1.0.0", "dependencies", "child");
    assert_eq!(expected.get(&child_edge).copied(), Some(&json!("1.0.0")));
    assert_eq!(
        native["importers"]["."]["dependencies"]["widget"]["version"],
        "1.0.0"
    );
    assert!(
        native["snapshots"]["widget@1.0.0"]["dependencies"]
            .get("unused")
            .is_none()
    );

    let mut damaged = native.clone();
    damaged["snapshots"]["widget@1.0.0"]["dependencies"]
        .as_object_mut()
        .unwrap()
        .remove("child")
        .unwrap();
    let missing = dependency_edges(&damaged);
    assert_eq!(
        expected
            .keys()
            .filter(|k| !missing.contains_key(*k))
            .collect::<Vec<_>>(),
        [&child_edge]
    );

    // Neither a Git parent nor an installed widget snapshot can supply this repair.
    damaged["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("widget@1.0.0")
        .unwrap();
    damaged["packages"]
        .as_object_mut()
        .unwrap()
        .remove("widget@1.0.0")
        .unwrap();
    let mut docs: Vec<_> = original.environment().into_iter().collect();
    docs.push(&damaged);
    fs::write(
        root.join("pnpm-lock.yaml"),
        serde_saphyr::to_string_multiple(&docs).unwrap(),
    )
    .unwrap();
    for args in [
        &["init", "-q"][..],
        &[
            "add",
            "package.json",
            "pnpm-lock.yaml",
            "pnpm-workspace.yaml",
            ".npmrc",
            ".pnpmfile.cjs",
            "policy.json",
        ],
        &[
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.org",
            "commit",
            "-qm",
            "damaged lock",
        ],
    ] {
        assert!(run(root, "git", args).status.success());
    }
    let mut effective = manifest;
    effective["dependencies"] = json!({"widget":"1.0.0"});
    settings["pnpmfileChecksum"] = native["pnpmfileChecksum"].clone();
    write(
        root,
        "context.json",
        &json!({"manifests":{".":effective},"configuration":settings}),
    );
    for opts in [&[][..], &["--context", "context.json"]] {
        let result = command(root, CLI)
            .args(["repair", "HEAD", "--allow-network"])
            .args(opts)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{opts:?}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        let repaired =
            locksmith::Lockfile::try_from(String::from_utf8(result.stdout).unwrap()).unwrap();
        assert_eq!(
            dependency_edges(repaired.project().unwrap()),
            expected,
            "{opts:?}"
        );
    }
    registry.finish();
}

#[test]
fn repair_executes_read_package_on_original_registry_declarations() {
    use base64::Engine;
    use sha2::{Digest, Sha256};
    let dir = tempdir().unwrap();
    let root = dir.path();
    let registry = Registry::serve(BTreeMap::from([
        (
            "widget",
            json!({"name":"widget","versions":{"1.0.0":{"policy":"replace", "dependencies":{"discarded":"1.0.0"}}}}),
        ),
        ("child", json!({"name":"child","versions":{"1.0.0":{}}})),
    ]));
    let hook = r#"const members = [];
    exports.hooks = { readPackage(pkg) {
      if (pkg.name === 'app' || pkg.name === 'member') members.push(pkg.name)
      if (pkg.effective) throw Error('workspace manifest applied twice')
      if (pkg.policy === 'replace') {
        if (members.join(',') !== 'app,member') throw Error('missing ordered workspace hook calls')
        if (pkg.dependencies.fromExtension !== '1.0.0') throw Error('missing package extension')
        pkg.dependencies = {child: '1.0.0'}
      }
      return pkg
    }, afterAllResolved(lock) {
      if (members.join(',') !== 'app,member') throw Error('incorrect final workspace hook state')
      if (process.env.NODE_ENV === 'reject-lock') throw Error('publication policy rejects lock')
      return lock
    }}"#;
    fs::write(root.join(".pnpmfile.cjs"), hook).unwrap();
    let checksum = format!(
        "sha256-{}",
        base64::engine::general_purpose::STANDARD.encode(Sha256::digest(hook))
    );
    write(
        root,
        "package.json",
        &json!({"name":"app","packageManager":"pnpm@10.34.9","dependencies":{"widget":"1.0.0"}}),
    );
    fs::write(root.join(".npmrc"), format!("registry={}\n", registry.base)).unwrap();
    fs::create_dir(root.join("member")).unwrap();
    write(root, "member/package.json", &json!({"name":"member"}));
    write(
        root,
        "pnpm-workspace.yaml",
        &json!({"packages":["member"],"pnpmfile":"hooks/../.pnpmfile.cjs","minimumReleaseAge":0,"packageExtensions":{"widget":{"dependencies":{"fromExtension":"1.0.0"}}}}),
    );
    write(
        root,
        "pnpm-lock.yaml",
        &json!({"lockfileVersion":"9.0","pnpmfileChecksum":checksum,"packageExtensionsChecksum":"sha256-nzY4fblpxo1485mmOq7qov9mROWfi+P1leSSrNywuSI=","importers":{".":{}}}),
    );
    for args in [
        vec!["init", "-q"],
        vec!["add", "."],
        vec![
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.org",
            "commit",
            "-qm",
            "target",
        ],
    ] {
        assert!(run(root, "git", &args).status.success());
    }
    let lock = output(run(root, CLI, &["repair", "HEAD", "--allow-network"]));
    assert_eq!(
        lock["snapshots"]["widget@1.0.0"]["dependencies"],
        json!({"child":"1.0.0"})
    );
    let mut effective: Value =
        serde_json::from_slice(&fs::read(root.join("package.json")).unwrap()).unwrap();
    effective["effective"] = json!(true);
    let settings: Value =
        serde_json::from_slice(&fs::read(root.join("pnpm-workspace.yaml")).unwrap()).unwrap();
    let mut context =
        json!({"manifests":{".":effective,"member":{"name":"member"}},"configuration":settings});
    context["configuration"]["pnpmfileChecksum"] = json!(checksum);
    context["configuration"]["pnpmfile"] = json!(".pnpmfile.cjs");
    write(root, "context.json", &context);
    let from_context = output(run(
        root,
        CLI,
        &[
            "repair",
            "HEAD",
            "--context",
            "context.json",
            "--allow-network",
        ],
    ));
    assert_eq!(from_context, lock);
    let rejected = command(root, CLI)
        .args([
            "repair",
            "HEAD",
            "--context",
            "context.json",
            "--allow-network",
        ])
        .env("NODE_ENV", "reject-lock")
        .output()
        .unwrap();
    assert!(
        rejected.stdout.is_empty()
            && !rejected.status.success()
            && String::from_utf8_lossy(&rejected.stderr)
                .contains("publication policy rejects lock")
    );
    context["configuration"]["pnpmfileChecksum"] = json!("stale");
    write(root, "context.json", &context);
    let stale = run(
        root,
        CLI,
        &[
            "repair",
            "HEAD",
            "--context",
            "context.json",
            "--allow-network",
        ],
    );
    assert!(!stale.status.success() && stale.stdout.is_empty());
    // A locally complete revision uses the same final lock check before --write.
    context["configuration"]["pnpmfileChecksum"] = json!(checksum);
    write(root, "context.json", &context);
    write(root, "pnpm-lock.yaml", &lock);
    assert!(
        run(root, "git", &["add", "pnpm-lock.yaml"])
            .status
            .success()
    );
    assert!(
        run(
            root,
            "git",
            &[
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.org",
                "commit",
                "-qm",
                "complete lock"
            ]
        )
        .status
        .success()
    );
    fs::write(root.join("pnpm-lock.yaml"), "working copy").unwrap();
    for options in [vec![], vec!["--allow-network"]] {
        let denied = command(root, CLI)
            .args(["repair", "HEAD", "--context", "context.json", "--write"])
            .args(options)
            .env("NODE_ENV", "reject-lock")
            .output()
            .unwrap();
        assert!(
            !denied.status.success()
                && denied.stdout.is_empty()
                && String::from_utf8_lossy(&denied.stderr)
                    .contains("publication policy rejects lock")
        );
        assert_eq!(
            fs::read_to_string(root.join("pnpm-lock.yaml")).unwrap(),
            "working copy"
        );
    }
    let requests = registry.finish();
    assert_eq!(
        requests.iter().map(|r| r.path.as_str()).collect::<Vec<_>>(),
        [
            "/widget", "/child", "/widget", "/child", "/widget", "/child"
        ]
    );
    assert!(
        requests
            .iter()
            .all(|r| r.accept.as_deref() == Some("application/json"))
    );
}

#[test]
fn repair_can_use_registry_evidence_when_parent_workspace_configuration_is_invalid() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let registry = Registry::serve(BTreeMap::from([(
        "dep",
        json!({"name": "dep", "versions": {"1.0.0": {}}}),
    )]));
    let git = |args: &[&str]| {
        let result = run(root, "git", args);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    };
    git(&["init", "-q"]);
    git(&["config", "user.name", "test"]);
    git(&["config", "user.email", "test@example.org"]);
    write(
        root,
        "package.json",
        &json!({"dependencies":{"dep":"1.0.0"}}),
    );
    let lock = json!({"lockfileVersion":"9.0","importers":{".":{}}});
    let mut parent_lock = lock.clone();
    parent_lock["snapshots"]["unused@1.0.0"] = json!({});
    write(root, "pnpm-lock.yaml", &parent_lock);
    fs::write(root.join("pnpm-workspace.yaml"), "packages: [\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "parent"]);

    write(root, "pnpm-lock.yaml", &lock);
    write(
        root,
        "pnpm-workspace.yaml",
        &json!({"registry":registry.base,"minimumReleaseAge":0}),
    );
    git(&["commit", "-qam", "repair target"]);
    let result = run(root, CLI, &["repair", "HEAD", "--allow-network"]);
    let requests = registry.finish();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].path, "/dep");
    assert!(String::from_utf8_lossy(&result.stderr).contains("skipping unusable parent"));
    assert_eq!(
        output(result)["importers"]["."]["dependencies"]["dep"]["version"],
        "1.0.0"
    );
}

#[cfg(unix)]
#[test]
fn file_override_evidence_is_relative_to_the_lockfile_and_network_is_opt_in() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("app");
    fs::create_dir(&root).unwrap();
    let registry = Registry::serve(BTreeMap::from([(
        "host",
        json!({"name":"host","versions":{"1.0.0":{"dependencies":{"leaf":"^1"}}}}),
    )]));
    for (path, route) in [(dir.path(), "outside"), (root.as_path(), "project")] {
        fs::write(
            path.join(".npmrc"),
            format!("registry={}/{route}/\n", registry.base),
        )
        .unwrap();
    }
    write(
        &root,
        "package.json",
        &json!({"packageManager":"pnpm@12.29.0","dependencies":{"host":"1.0.0"}}),
    );
    let absolute = format!(
        "file:{}",
        root.canonicalize().unwrap().join("x.tgz").display()
    );
    for (selector, target, offline, online) in [
        ("host>leaf@^1", "file:./x.tgz", 1, 0),
        ("host>leaf@^3", "file:./x.tgz", 1, 1),
        ("host>leaf@*", "file:./x.tgz", 0, 0),
        ("leaf", absolute.as_str(), 0, 0),
    ] {
        let rules = json!({"host>leaf:prod":"file:a:/../x.tgz", selector:target});
        write(
            &root,
            "pnpm-workspace.yaml",
            &json!({"packages":[],"pmOnFail":"ignore","overrides":rules}),
        );
        write(
            &root,
            "pnpm-lock.yaml",
            &json!({
                "lockfileVersion":"9.0","overrides":rules,
                "importers":{".":{"dependencies":{"host":{"specifier":"1.0.0","version":"1.0.0"}}}},
                "packages":{
                    "host@1.0.0":{"resolution":{"integrity":INTEGRITY}},
                    "leaf@file:x.tgz":{"version":"7.0.0","resolution":{"tarball":"file:x.tgz","integrity":INTEGRITY}}
                },
                "snapshots":{"host@1.0.0":{"dependencies":{"leaf":"file:x.tgz"}},"leaf@file:x.tgz":{}}
            }),
        );
        write(
            dir.path(),
            "context.json",
            &json!({
                "manifests":{".":{"packageManager":"pnpm@12.29.0","dependencies":{"host":"1.0.0"}}},
                "configuration":{"pmOnFail":"ignore","overrides":rules}
            }),
        );
        let repair = run(
            dir.path(),
            CLI,
            &["repair", "app/pnpm-lock.yaml", "--context", "context.json"],
        );
        assert_eq!(
            repair.status.code(),
            Some(offline),
            "{selector}: {}",
            String::from_utf8_lossy(&repair.stderr)
        );
        if offline == 0 {
            assert_eq!(
                repair.stdout,
                fs::read(root.join("pnpm-lock.yaml")).unwrap()
            );
        }
        let mut args = vec!["validate", "app/pnpm-lock.yaml", "--workspace", "--json"];
        for expected in [offline, online] {
            let result = run(dir.path(), CLI, &args);
            assert_eq!(
                result.status.code(),
                Some(expected),
                "{selector} {args:?}: {}",
                String::from_utf8_lossy(&result.stdout)
            );
            let report: Value = serde_json::from_slice(&result.stdout).unwrap();
            assert_eq!(report["ok"], expected == 0);
            args.push("--allow-network");
        }
    }
    assert_eq!(
        registry
            .finish()
            .into_iter()
            .map(|r| r.path)
            .collect::<Vec<_>>(),
        ["/project/host", "/project/host"]
    );
}

#[cfg(unix)]
#[test]
fn file_override_lookup_keeps_the_effective_linked_manifest() {
    use base64::Engine;
    use sha2::{Digest, Sha256};
    let dir = tempdir().unwrap();
    let root = dir.path();
    let registry = Registry::serve(BTreeMap::from([(
        "host",
        json!({"name":"host","versions":{"1.0.0":{"dependencies":{"leaf":"^1"}}}}),
    )]));
    fs::write(root.join(".npmrc"), format!("registry={}\n", registry.base)).unwrap();
    let hook = r#"let touched = false;
exports.hooks = { readPackage(pkg) {
  if (pkg.name === "local") {
    if (pkg.version === "4.0.0") throw Error("unsupported local version")
    pkg.version = touched ? "2.0.0" : "1.0.0"
    touched = true
  }
  return pkg
}}"#;
    fs::write(root.join(".pnpmfile.cjs"), hook).unwrap();
    let checksum = format!(
        "sha256-{}",
        base64::engine::general_purpose::STANDARD.encode(Sha256::digest(hook))
    );
    write(
        root,
        "package.json",
        &json!({"packageManager":"pnpm@12.29.0","dependencies":{"local":"^1","host":"1.0.0"}}),
    );
    fs::create_dir(root.join("local")).unwrap();
    write(
        root,
        "local/package.json",
        &json!({"name":"local","version":"3.0.0"}),
    );
    let rules = json!({"host>leaf:prod":"file:a:/../x.tgz","host>leaf@^1":"file:./x.tgz"});
    write(
        root,
        "pnpm-workspace.yaml",
        &json!({"packages":[],"pmOnFail":"ignore","linkWorkspacePackages":true,"pnpmfile":".pnpmfile.cjs","overrides":rules}),
    );
    write(
        root,
        "pnpm-lock.yaml",
        &json!({
            "lockfileVersion":"9.0","pnpmfileChecksum":checksum,"overrides":rules,
            "importers":{".":{"dependencies":{"host":{"specifier":"1.0.0","version":"1.0.0"},"local":{"specifier":"^1","version":"link:local"}}}},
            "packages":{
              "host@1.0.0":{"resolution":{"integrity":INTEGRITY}},
              "leaf@file:x.tgz":{"version":"7.0.0","resolution":{"tarball":"file:x.tgz","integrity":INTEGRITY}}
            },
            "snapshots":{"host@1.0.0":{"dependencies":{"leaf":"file:x.tgz"}},"leaf@file:x.tgz":{}}
        }),
    );
    let result = run(root, CLI, &["validate", "--workspace", "--allow-network"]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    write(
        root,
        "local/package.json",
        &json!({"name":"local","version":"4.0.0"}),
    );
    let failed = run(root, CLI, &["validate", "--workspace", "--allow-network"]);
    let stderr = String::from_utf8_lossy(&failed.stderr);
    assert!(!failed.status.success());
    assert!(stderr.contains("unsupported local version"), "{stderr}");
    assert_eq!(registry.finish().len(), 1);
}
