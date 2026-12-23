use super::*;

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
fn inspect_reads_a_peers_publish_directory_manifest_for_links_and_file_installs() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_input(
        root,
        "packages/host/package.json",
        r#"{"name":"host","version":"1.1.0","publishConfig":{"directory":"dist"}}"#,
    );
    write_input(
        root,
        "packages/host/dist/package.json",
        r#"{"name":"host","version":"2.0.0"}"#,
    );
    for reference in ["link:packages/host/dist", "file:packages/host/dist"] {
        let mut doc = json!({
            "lockfileVersion":"9.0",
            "importers":{".":{"dependencies":{"plugin":{"specifier":"1","version":"1.0.0"}}},"packages/host":{"publishDirectory":"dist"}},
            "packages":{"plugin@1.0.0":{"resolution":{},"peerDependencies":{"host":"^1"}}},
            "snapshots":{"plugin@1.0.0":{"dependencies":{"host":reference}}}
        });
        if reference.starts_with("file:") {
            let key = format!("host@{reference}");
            doc["packages"][&key] =
                json!({"resolution":{"type":"directory","directory":"packages/host/dist"}});
            doc["snapshots"][key] = json!({});
        }
        write_input(root, "pnpm-lock.yaml", doc.to_string());
        let out = Command::new(CLI)
            .current_dir(root)
            .args(["inspect", "--json"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", report(&out));
        let result: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(result["peers"][0]["status"], "outOfRange");
        assert_eq!(result["peers"][0]["resolvedVersion"], "2.0.0");
    }
}

#[test]
fn an_unreadable_file_provider_does_not_hide_other_peer_diagnostics() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let doc = json!({
        "lockfileVersion":"9.0",
        "importers":{".":{"dependencies":{"plugin":{"specifier":"1","version":"1.0.0"}}}},
        "packages":{
            "plugin@1.0.0":{"resolution":{},"peerDependencies":{"host":"^1","other":"^1"}},
            "host@file:vendor/host":{"resolution":{"type":"directory","directory":"vendor/host"}}
        },
        "snapshots":{"plugin@1.0.0":{"dependencies":{"host":"file:vendor/host"}},"host@file:vendor/host":{}}
    });
    write_input(root, "pnpm-lock.yaml", doc.to_string());
    let manifest = root.join("vendor/host/package.json");
    fs::create_dir_all(manifest.parent().unwrap()).unwrap();
    fs::write(&manifest, [0xff]).unwrap();
    let inspect = || {
        Command::new(CLI)
            .current_dir(root)
            .args(["inspect", "--json"])
            .output()
            .unwrap()
    };
    let out = inspect();
    assert!(out.status.success(), "{}", report(&out));
    assert!(String::from_utf8_lossy(&out.stderr).contains("package.json"));
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    let issues = result["peers"].as_array().unwrap();
    assert!(issues.iter().any(|item| item["peer"] == "host"
        && item["status"] == "unknown"
        && item["reason"] == "providerVersion"));
    assert!(
        issues
            .iter()
            .any(|item| item["peer"] == "other" && item["status"] == "missing")
    );
    fs::write(&manifest, "{").unwrap();
    let bad = inspect();
    assert_eq!(bad.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&bad.stderr).contains("package.json"));
}

#[cfg(unix)]
#[test]
fn a_loop_in_a_linked_manifest_path_reports_an_unknown_peer() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::os::unix::fs::symlink("loop", root.join("loop")).unwrap();
    let doc = json!({
        "lockfileVersion":"9.0",
        "importers":{".":{"dependencies":{"plugin":{"specifier":"1","version":"1.0.0"}}}},
        "packages":{"plugin@1.0.0":{"resolution":{},"peerDependencies":{"host":"^1"}}},
        "snapshots":{"plugin@1.0.0":{"dependencies":{"host":"link:loop"}}}
    });
    write_input(root, "pnpm-lock.yaml", doc.to_string());
    let out = Command::new(CLI)
        .current_dir(root)
        .args(["inspect", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", report(&out));
    assert!(String::from_utf8_lossy(&out.stderr).contains("loop"));
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(result["peers"][0]["status"], "unknown");
}
