use super::*;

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
fn legacy_manifest_and_workspace_settings_follow_the_runner_sources() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let settings = "packages: []\nautoInstallPeers: false\noverrides: {yaml-rule: 2.0.0}\n";
    write_input(root, "pnpm-workspace.yaml", settings);
    // Source boundaries are significant even within pnpm 10. Native
    // 9.15.9 and 10.34.9 were also checked with offline lockfile-only installs.
    for (runner, yaml_flags, yaml_rules) in [
        ("9.15.9", false, false),
        ("10.4.0", false, false),
        ("10.5.0", false, false),
        ("10.5.1", false, true),
        ("10.6.0", true, true),
        ("10.34.9", true, true),
    ] {
        for (root_override, root_wins) in [
            (None, false),
            (Some(json!({})), false),
            (Some(json!({"root-rule":"1.0.0"})), true),
        ] {
            let mut manifest = json!({
                "packageManager":format!("pnpm@{runner}"),
                "pnpm":{"autoInstallPeers":false}
            });
            if let Some(rules) = &root_override {
                manifest["pnpm"]["overrides"] = rules.clone();
            }
            write_input(root, "package.json", &manifest);
            let mut locked = json!({
                "lockfileVersion":"9.0",
                "settings":{"autoInstallPeers":!yaml_flags,"excludeLinksFromLockfile":false},
                "importers":{".":{}}
            });
            if root_wins {
                locked["overrides"] = root_override.clone().unwrap();
            } else if yaml_rules {
                locked["overrides"] = json!({"yaml-rule":"2.0.0"});
            }
            write_input(root, "pnpm-lock.yaml", &locked);
            check_workspace(root, 0, (runner, root_override));
        }
    }
}

#[test]
fn legacy_npmrc_only_applies_flags_the_runner_supports() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_input(root, "pnpm-workspace.yaml", "packages: []\n");
    write_input(
        root,
        ".npmrc",
        "auto-install-peers=false\ndedupe-peers=true\ninject-workspace-packages=true\ndedupe-injected-deps=false\nproject-scoped-optional-peers=true\n",
    );
    for (runner, dedupe, injected) in [
        ("9.15.9", false, false),
        ("10.0.0", false, true),
        ("10.32.0", false, true),
        ("10.33.0", true, true),
        ("10.34.9", true, true),
    ] {
        write_input(
            root,
            "package.json",
            json!({"packageManager":format!("pnpm@{runner}")}),
        );
        let mut locked = json!({
            "lockfileVersion":"9.0",
            "settings":{"autoInstallPeers":false,"excludeLinksFromLockfile":false},
            "importers":{".":{}}
        });
        if dedupe {
            locked["settings"]["dedupePeers"] = true.into();
        }
        if injected {
            locked["settings"]["injectWorkspacePackages"] = true.into();
        }
        write_input(root, "pnpm-lock.yaml", &locked);
        check_workspace(root, 0, runner);
    }
}

#[test]
fn grouped_overrides_resolve_root_references_without_reclassifying_a_flat_selector() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_input(
        root,
        "package.json",
        json!({"packageManager":"pnpm@12.24.0","dependencies":{"target":"2.0.0"}}),
    );
    let mut locked = json!({
        "lockfileVersion":"9.0",
        "importers":{".":{"dependencies":{"target":{"specifier":"2.0.0","version":"2.0.0"}}}},
        "packages":{"target@2.0.0":{"resolution":{"integrity":"sha512-dGVzdA=="}}},
        "snapshots":{"target@2.0.0":{}}
    });
    for (declaration, package) in [
        (
            "overrides: {rules: {leaf: '$target'}, unused: ignore}",
            "leaf",
        ),
        ("overrides: {rules: '$target'}", "rules"),
    ] {
        write_input(
            root,
            "pnpm-workspace.yaml",
            format!("packages: []\npmOnFail: ignore\n{declaration}\n"),
        );
        locked["overrides"] = json!({package:"2.0.0"});
        write_input(root, "pnpm-lock.yaml", &locked);
        check_workspace(root, 0, declaration);
    }
}

#[test]
fn grouped_specifier_yaml_preserves_numeric_spelling() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_input(
        root,
        "package.json",
        json!({"packageManager":"pnpm@12.24.0"}),
    );
    let mut lock = json!({
        "lockfileVersion":"9.0",
        "importers":{".":{}},
        "overrides":{"z":"1.20", "a":"1.20"}
    });
    for spec in ["1.20", "'1.20'"] {
        let workspace = format!(
            "packages: []\npmOnFail: ignore\ncatalog: {{entries: {{leaf: {spec}}}}}\ncatalogs: {{tools: {{leaf: {spec}}}}}\noverrides: {{rules: {{z: {spec}, a: '1.20'}}}}\n"
        );
        write_input(root, "pnpm-workspace.yaml", workspace);
        write_input(root, "pnpm-lock.yaml", &lock);
        check_workspace(root, 0, spec);
        lock["overrides"]["z"] = "1.2".into();
        write_input(root, "pnpm-lock.yaml", &lock);
        let result = check_workspace(root, 1, spec);
        assert!(String::from_utf8_lossy(&result.stderr).contains("overrides"));
        lock["overrides"]["z"] = "1.20".into();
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
fn pruning_a_removed_patch_checks_the_surviving_files_and_policies() {
    for (grouped, keep_other, id) in [
        (true, true, "."),
        (false, true, "."),
        (false, false, "."),
        (false, false, "apps/web"),
    ] {
        let repo = Repo::new();
        let rootless = id != ".";
        if rootless {
            fs::remove_file(repo.0.path().join("package.json")).unwrap();
        }
        let manifest = |version: &str| {
            repo.write(
                &format!("{id}/package.json"),
                &json!({"private":true,"dependencies":{"lib":version}}).to_string(),
            )
        };
        manifest("1.0.0");
        let before = if grouped {
            json!({"unused":"prune","rules":{"lib@1.0.0":"old.patch","other":{"path":"other.patch","unused":"warn"}}})
        } else if keep_other {
            // Removing the only structured entry can leave a flat map of paths.
            json!({"lib@1.0.0":{"path":"old.patch","unused":"prune"}, "other":"other.patch"})
        } else {
            json!({"lib@1.0.0":{"path":"old.patch","unused":"prune"}})
        };
        let after = if grouped {
            json!({"unused":"prune","rules":{"other":{"path":"other.patch","unused":"warn"}}})
        } else if keep_other {
            json!({"other":"other.patch"})
        } else {
            Value::Null
        };
        let workspace = |patches: &Value| {
            let mut value = json!({"packages": if rootless {vec!["apps/*"]} else {vec![]}});
            if !patches.is_null() {
                value["patchedDependencies"] = patches.clone();
            }
            repo.write("pnpm-workspace.yaml", &value.to_string());
        };
        workspace(&before);
        // pnpm hashes the normalized patch contents with SHA-256.
        let hash = "01d09d19c2139a46aebfb577780d123d7396e97201bc7ead210a2ebff8239dee";
        repo.write("old.patch", "old\n");
        repo.write("other.patch", "old\n");
        let mut original = json!({"lockfileVersion":"9.0","settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
            "patchedDependencies":{"lib@1.0.0":hash},
            "importers":{(id):{"dependencies":{"lib":{"specifier":"1.0.0","version":format!("1.0.0(patch_hash={hash})")}}}},
            "packages":{"lib@1.0.0":{"resolution":{"integrity":"sha512-lib"}}},
            "snapshots":{format!("lib@1.0.0(patch_hash={hash})"):{}}
        });
        let mut installed =
            json!({"lockfileVersion":"9.0","settings":original["settings"],"importers":{(id):{}}});
        if keep_other {
            original["patchedDependencies"]["other"] = hash.into();
            installed["patchedDependencies"] = json!({"other":hash});
        }
        repo.write("pnpm-lock.yaml", &original.to_string());
        repo.commit("install patched dependency");
        for args in [&["validate", "--workspace"][..], &["repair", "--check"]] {
            let out = repo.cmd(CLI, args);
            assert!(out.status.success(), "{}", report(&out));
        }
        if grouped {
            // The entry has its own warn policy, which overrides the group.
            workspace(&json!({"unused":"prune","rules":{"lib@1.0.0":"old.patch"}}));
            let out = repo.cmd(CLI, &["converge", "HEAD"]);
            assert!(!out.status.success() && report(&out).contains("patchedDependencies"));
            workspace(&json!({"unused":"ignore","rules":after["rules"]}));
            let out = repo.cmd(CLI, &["converge", "HEAD"]);
            assert!(!out.status.success() && report(&out).contains("patchedDependencies"));
        }
        workspace(&after);
        let version = "2.0.0";
        manifest(version);
        installed["importers"][id]["dependencies"]["lib"] =
            json!({"specifier":version,"version":version});
        installed["packages"] = json!({"lib@2.0.0":{"resolution":{"integrity":"sha512-new"}}});
        installed["snapshots"] = json!({"lib@2.0.0":{}});
        repo.write("pnpm-lock.yaml", &installed.to_string());
        fs::remove_file(repo.0.path().join("old.patch")).unwrap();
        let result = repo.cmd(CLI, &["converge", "HEAD"]);
        assert!(result.status.success(), "{}", report(&result));
        assert_eq!(graph(&result.stdout), installed);
        if keep_other {
            repo.write("other.patch", "changed");
            let result = repo.cmd(CLI, &["converge", "HEAD"]);
            assert!(!result.status.success() && report(&result).contains("other.patch"));
        }
    }
}

#[test]
fn permission_pruning_only_allows_removing_unused_package_decisions() {
    let repo = Repo::new();
    repo.write(
        "package.json",
        r#"{"packageManager":"pnpm@12.31.0","dependencies":{"@scope/kept":"1.0.0"}}"#,
    );
    let setup = |rules: Value, builds: Value| {
        let mut config = json!({"packages":[], "permissions":{"unused":"prune","rules":rules}});
        if !builds.is_null() {
            config["allowBuilds"] = builds;
        }
        repo.write("pnpm-workspace.yaml", &config.to_string());
    };
    let kept = json!({"@scope/kept":{"build":true}});
    let stale = json!({"@scope/kept":{"build":true},"removed":{"skills":["guide"]}});
    let old_builds = json!({"@scope/gone@1.0.0":false});
    setup(stale.clone(), old_builds.clone());
    let doc = json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{"@scope/kept":{"specifier":"1.0.0","version":"1.0.0"}}}},
        "packages":{"@scope/kept@1.0.0":{"resolution":{}}},"snapshots":{"@scope/kept@1.0.0":{}}});
    repo.write(
        "pnpm-lock.yaml",
        &with_recorded_manager("12.31.0", &doc.to_string()),
    );
    repo.commit("permission decisions");
    for (rules, builds, ok) in [
        (kept.clone(), old_builds.clone(), true),
        (stale, Value::Null, true),
        (kept.clone(), Value::Null, true),
        (json!({}), Value::Null, false),
        (json!({"@scope/kept":{"build":false}}), Value::Null, false),
        (kept.clone(), json!({"@scope/gone@1.0.0":true}), false),
        (kept, json!({"added":true}), false),
    ] {
        setup(rules, builds);
        let out = repo.cmd(CLI, &["converge", "HEAD", "--check"]);
        assert_eq!(out.status.success(), ok, "{}", report(&out));
    }
    for (policy, key, value, expected) in [
        ("prune", "missing", json!("set this to true or false"), true),
        ("prune", "missing", json!("^1"), false),
        ("warn", "missing", json!(true), false),
        (
            "prune",
            "https://example.invalid/repo.git",
            json!(false),
            false,
        ),
        (
            "prune",
            "tool@git+https://example.invalid/repo.git",
            json!(false),
            false,
        ),
        (
            "prune",
            "tool@git+https://example.invalid/repo.git#deadbeef",
            json!(false),
            true,
        ),
        ("prune", "crate:rust_tool", json!(false), true),
        ("prune", "", json!(false), false),
    ] {
        let mut config = json!({"packages":[],"permissions":{"unused":policy,"rules":{}},"allowBuilds":{key:value}});
        repo.write("pnpm-workspace.yaml", &config.to_string());
        repo.commit("configure workspace permissions");
        config.as_object_mut().unwrap().remove("allowBuilds");
        repo.write("pnpm-workspace.yaml", &config.to_string());
        let out = repo.cmd(CLI, &["converge", "HEAD", "--check"]);
        assert_eq!(out.status.success(), expected, "{key}: {}", report(&out));
    }
}

#[test]
fn permission_pruning_keeps_resolved_names_across_versions_and_workspace_links() {
    let repo = Repo::new();
    repo.write(
        "package.json",
        r#"{"packageManager":"pnpm@12.31.0","dependencies":{"builder":"2.0.0","alias":"workspace:actual@*","tool":"crate:tool@1.0.0"}}"#,
    );
    repo.write(
        "packages/actual/package.json",
        r#"{"name":"actual","version":"2.0.0"}"#,
    );
    repo.write("packages/other/package.json", r#"{"name":"other"}"#);
    let doc = json!({"lockfileVersion":"9.0","importers":{
        ".":{"dependencies":{
            "builder":{"specifier":"2.0.0","version":"2.0.0"},
            "tool":{"specifier":"crate:tool@1.0.0","version":"crate:tool@1.0.0"},
            "alias":{"specifier":"workspace:actual@*","version":"link:packages/actual"}
        }},"packages/actual":{},"packages/other":{}},
        "packages":{"builder@2.0.0":{"resolution":{}},"tool@crate:tool@1.0.0":{"resolution":{}}},
        "snapshots":{"builder@2.0.0":{},"tool@crate:tool@1.0.0":{}}});
    repo.write(
        "pnpm-lock.yaml",
        &with_recorded_manager("12.31.0", &doc.to_string()),
    );
    let mut config = json!({"packages":["packages/*"],"permissions":{"unused":"prune",
        "rules":{"other":{"build":false},"alias":{"build":true}}},
        "allowBuilds":{"builder@1.0.0":true,"actual@1.0.0":false,"crate:tool":true,"missing":true}});
    repo.write("pnpm-workspace.yaml", &config.to_string());
    repo.commit("permissions for installed and linked packages");
    config["allowBuilds"]
        .as_object_mut()
        .unwrap()
        .remove("missing");
    repo.write("pnpm-workspace.yaml", &config.to_string());
    let out = repo.cmd(CLI, &["converge", "HEAD", "--check"]);
    assert!(out.status.success(), "{}", report(&out));
    for key in [
        "builder@1.0.0",
        "actual@1.0.0",
        "other",
        "alias",
        "crate:tool",
    ] {
        let mut edited = config.clone();
        edited["allowBuilds"].as_object_mut().unwrap().remove(key);
        edited["permissions"]["rules"]
            .as_object_mut()
            .unwrap()
            .remove(key);
        repo.write("pnpm-workspace.yaml", &edited.to_string());
        let out = repo.cmd(CLI, &["converge", "HEAD", "--check"]);
        assert!(
            !out.status.success() && report(&out).contains("removed permission"),
            "{key}: {}",
            report(&out)
        );
    }
}

#[test]
fn permission_pruning_checks_the_manifest_of_a_linked_nonmember() {
    let repo = Repo::new();
    repo.write("package.json", r#"{"packageManager":"pnpm@12.31.0"}"#);
    repo.write(
        "apps/web/package.json",
        r#"{"dependencies":{"alias":"link:../../vendor/tool","data":"link:../../vendor/data"}}"#,
    );
    repo.write(
        "vendor/tool/package.json",
        r#"{"name":"external","version":"1.0.0"}"#,
    );
    repo.write("vendor/data/index.js", "module.exports = 42");
    let doc = json!({"lockfileVersion":"9.0","importers":{".":{},"apps/web":{"dependencies":{
        "alias":{"specifier":"link:../../vendor/tool","version":"link:../../vendor/tool"},
        "data":{"specifier":"link:../../vendor/data","version":"link:../../vendor/data"}
    }}}});
    repo.write(
        "pnpm-lock.yaml",
        &with_recorded_manager("12.31.0", &doc.to_string()),
    );
    let setup = |rules: Value| {
        repo.write(
            "pnpm-workspace.yaml",
            &json!({"packages":["apps/*"],
        "permissions":{"unused":"prune","rules":rules}})
            .to_string(),
        )
    };
    setup(json!({"external":{"build":false},"gone":{"build":false}}));
    repo.commit("permissions for a linked directory");
    setup(json!({"external":{"build":false}}));
    let kept = repo.cmd(CLI, &["converge", "HEAD", "--check"]);
    assert!(kept.status.success(), "{}", report(&kept));
    setup(json!({}));
    let removed = repo.cmd(CLI, &["converge", "HEAD", "--check"]);
    assert!(
        !removed.status.success() && report(&removed).contains("external"),
        "{}",
        report(&removed)
    );
}

#[test]
fn permission_pruning_checks_external_aliases_without_expanding_the_workspace() {
    let repo = Repo::new();
    repo.write(
        "ws/package.json",
        r#"{"packageManager":"pnpm@12.31.0","dependencies":{"alias":"link:../tool"}}"#,
    );
    let doc = json!({"lockfileVersion":"9.0","importers":{".":{"dependencies":{
        "alias":{"specifier":"link:../tool","version":"link:../tool"}
    }}}});
    repo.write(
        "ws/pnpm-lock.yaml",
        &with_recorded_manager("12.31.0", &doc.to_string()),
    );
    let setup = |rules: Value| {
        repo.write(
            "ws/pnpm-workspace.yaml",
            &json!({"packages":[],"permissions":{"unused":"prune","rules":rules}}).to_string(),
        );
    };
    setup(json!({"alias":{"build":false},"actual":{"build":true},"gone":{"build":false}}));
    repo.write("tool/package.json", "invalid json");
    repo.commit("link to a directory outside the lockfile root");
    let check = || repo.cmd(CLI, &["-C", "ws", "converge", "HEAD", "--check"]);
    let expanded = || {
        repo.cmd(
            CLI,
            &[
                "-C",
                "ws",
                "--workspace-root",
                "..",
                "converge",
                "HEAD",
                "--check",
            ],
        )
    };
    setup(json!({"alias":{"build":false},"actual":{"build":true}}));
    let unrelated = check();
    assert!(unrelated.status.success(), "{}", report(&unrelated));
    let invalid = expanded();
    assert!(
        !invalid.status.success() && report(&invalid).contains("no usable linked package manifest"),
        "{}",
        report(&invalid)
    );
    setup(json!({"actual":{"build":true}}));
    let alias = check();
    assert!(
        !alias.status.success() && report(&alias).contains("removed permission for alias"),
        "{}",
        report(&alias)
    );

    repo.write(
        "tool/package.json",
        r#"{"name":"actual","version":"1.0.0"}"#,
    );
    setup(json!({"alias":{"build":false}}));
    let actual = expanded();
    assert!(
        !actual.status.success() && report(&actual).contains("removed permission for actual"),
        "{}",
        report(&actual)
    );
}

#[test]
fn permission_pruning_matches_pnpm_for_links_only_in_snapshots() {
    // pnpm 12.31 prunes both names when only an override links the directory.
    for group in ["dependencies", "optionalDependencies"] {
        let repo = Repo::new();
        repo.write(
            "package.json",
            r#"{"packageManager":"pnpm@12.31.0","dependencies":{"parent":"1.0.0"}}"#,
        );
        repo.write(
            "vendor/tool/package.json",
            r#"{"name":"actual","version":"1.0.0"}"#,
        );
        let overrides = json!({"parent>alias":"link:vendor/tool"});
        let doc = json!({"lockfileVersion":"9.0","overrides":overrides,
            "importers":{".":{"dependencies":{"parent":{"specifier":"1.0.0","version":"1.0.0"}}}},
            "packages":{"parent@1.0.0":{"resolution":{}}},
            "snapshots":{"parent@1.0.0":{group:{"alias":"link:vendor/tool"}}}});
        repo.write(
            "pnpm-lock.yaml",
            &with_recorded_manager("12.31.0", &doc.to_string()),
        );
        let setup = |rules: Value| {
            repo.write(
                "pnpm-workspace.yaml",
                &json!({"packages":[], "overrides":overrides,
                "permissions":{"unused":"prune","rules":rules}})
                .to_string(),
            );
        };
        setup(json!({"alias":{"build":false},"actual":{"build":true}}));
        repo.commit("override a transitive dependency with a link");
        setup(json!({}));
        let out = repo.cmd(CLI, &["converge", "HEAD", "--check"]);
        assert!(out.status.success(), "{group}: {}", report(&out));
    }
}

#[test]
fn converge_checks_the_patch_file_named_by_a_detailed_rule() {
    let repo = Repo::new();
    let version = "12.30.1";
    repo.write("package.json", r#"{"packageManager":"pnpm@12.30.1"}"#);
    let patch = "diff --git a/index.js b/index.js\n--- a/index.js\n+++ b/index.js\n@@ -1 +1 @@\n-old\n+new\n";
    let hash = "39d1d17e986e1d5203cab3cb5cf582396a95b3b12c3d7ae535677c53afca149c";
    repo.write("pnpm-workspace.yaml","packages: []\npatchedDependencies:\n  rules:\n    'lib@1.2+build': {path: lib.patch, unused: warn}\n");
    repo.write("lib.patch", patch);
    let doc = json!({"lockfileVersion":"9.0","importers":{".":{}},"patchedDependencies":{"lib@1.2+build":hash}});
    repo.write(
        "pnpm-lock.yaml",
        &with_recorded_manager(version, &doc.to_string()),
    );
    repo.commit("record a detailed patch rule");
    let result = repo.cmd(CLI, &["converge", "HEAD"]);
    assert!(result.status.success(), "{}", report(&result));
    repo.write("lib.patch", &patch.replace("+new", "+changed"));
    let result = repo.cmd(CLI, &["converge", "HEAD"]);
    assert!(
        !result.status.success() && report(&result).contains("lib.patch"),
        "{}",
        report(&result)
    );
}

#[test]
fn explicit_runner_decodes_compact_patches_before_inspecting_or_validating() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let compact = json!({"lockfileVersion":"13.0","settings":{"patchedDependencies":{
        "lib@>=1.0.0 <1.0.9007199254740991":"outer",
        "lib@>=1.0.1 <1.0.9007199254740990":"inner"
    }},"projects":{".":{"dependencies":{"lib":"1.1.0"}}},"packages":{"lib@1.1.0":{"integrity":"sha512-lib"}}});
    for yaml in [
        compact.to_string(),
        with_recorded_manager("12.29.0", &compact.to_string()),
    ] {
        write_input(root, "pnpm-lock.yaml", yaml);
        for command in ["validate", "inspect"] {
            for (runner, ok) in [("12.29.0", false), ("12.30.1", true)] {
                let result = Command::new(CLI)
                    .current_dir(root)
                    .args([command, "--pnpm-version", runner])
                    .output()
                    .unwrap();
                assert_eq!(
                    result.status.success(),
                    ok,
                    "{command} {runner}: {}",
                    report(&result)
                );
                if !ok {
                    assert!(report(&result).contains("competing patches"));
                }
            }
        }
    }
}

#[test]
fn standalone_validation_uses_the_full_pnpm_version_for_patch_ranges() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let doc = json!({"lockfileVersion":"9.0",
        "patchedDependencies":{"lib@>=1.0.0 <1.0.9007199254740991":"selected"},
        "importers":{".":{"dependencies":{"lib":{"specifier":"1.1.0","version":"1.1.0"}}}},
        "packages":{"lib@1.1.0":{"resolution":{}}},"snapshots":{"lib@1.1.0":{}}
    });
    for text in [
        doc.to_string(),
        with_recorded_manager("12.29.0", &doc.to_string()),
    ] {
        write_input(root, "pnpm-lock.yaml", text);
        for (args, status) in [
            (&["validate"][..], 1),
            (&["validate", "--pnpm-version", "12.29.0"], 1),
            (&["validate", "--pnpm-version", "12.30.1"], 0),
        ] {
            let output = Command::new(CLI)
                .current_dir(root)
                .args(args)
                .output()
                .unwrap();
            assert_eq!(
                output.status.code(),
                Some(status),
                "{args:?}: {}",
                report(&output)
            );
            if status == 1 {
                assert!(report(&output).contains("patchedDependencies"));
            }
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
fn validate_reports_delegated_workspace_configuration_instead_of_ignoring_it() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_input(
        root,
        "package.json",
        json!({"packageManager":"pnpm@12.21.0"}),
    );
    write_input(
        root,
        "pnpm-workspace.yaml",
        "packages: []\npmOnFail: ignore\ninclude: {./delegated.yaml: [overrides]}\n",
    );
    write_input(root, "delegated.yaml", "overrides: {leaf: '1.0.0'}");
    write_input(
        root,
        "pnpm-lock.yaml",
        json!({"lockfileVersion":"9.0","importers":{".":{}}}),
    );
    let output = check_workspace(root, 2, ());
    assert!(String::from_utf8_lossy(&output.stderr).contains("delegated settings"));
}
