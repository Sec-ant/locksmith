use super::{cfg, install};
use locksmith::Lockfile;
use serde_json::{Value, json};
use std::fs;
use std::process::Command;

#[test]
#[ignore = "requires PNPM_BIN and registry access"]
fn optional_extension_exclusions_match_a_clean_install_in_merge_and_repair() {
    use locksmith::{MergeContext, MergeTarget, RepairContext, merge, repair};
    use std::collections::BTreeMap;

    let root = tempfile::tempdir().unwrap();
    let store = root.path().join("store");
    let before = json!({"packages":[],"ignoredOptionalDependencies":["is-buf*"]});
    let mut after = before.clone();
    after["packageExtensions"] =
        json!({"is-number@7":{"optionalDependencies":{"is-buffer":"2.0.5"}}});
    let old = cfg(&before);
    let final_config = cfg(&after);
    let prepare = |name: &str, parent: bool, settings: &Value| {
        let dir = root.path().join(name);
        fs::create_dir(&dir).unwrap();
        let mut manifest =
            json!({"private":true,"pnpm":settings,"dependencies":{"is-buffer":"2.0.5"}});
        if parent {
            manifest["dependencies"]["is-number"] = json!("7.0.0");
        }
        fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
        fs::write(dir.join("pnpm-workspace.yaml"), settings.to_string()).unwrap();
        install(&dir, &store, false);
        let text = fs::read_to_string(dir.join("pnpm-lock.yaml")).unwrap();
        (manifest, Lockfile::parse(&text).unwrap())
    };
    let (_, base) = prepare("base", false, &before);
    let (_, ours) = prepare("ours", true, &before);
    let (_, theirs) = prepare("theirs", false, &after);
    let (manifest, native) = prepare("native", true, &after);
    let manifests = BTreeMap::from([(".".into(), manifest)]);
    let patches = BTreeMap::new();
    let ctx = MergeContext {
        target: MergeTarget::Ours,
        manifests: &manifests,
        configurations: [&old, &old, &final_config],
        configuration: &final_config,
        patches: &patches,
        registry: None,
    };
    let merged = merge(&base, &ours, &theirs, Some(&ctx)).unwrap();
    let expected = native.project().unwrap();
    let mut damaged = expected.clone();
    damaged["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("is-number@7.0.0");
    let repaired = repair(
        &damaged.to_string(),
        &RepairContext {
            manifests: &manifests,
            configuration: &final_config,
            parents: &[(&ours, &old)],
            patches: &patches,
            registry: None,
            no_orphans: false,
        },
    )
    .unwrap();
    for result in [&merged, &repaired] {
        assert_eq!(
            result.project().unwrap()["importers"],
            expected["importers"]
        );
        assert_eq!(
            result.project().unwrap()["snapshots"],
            expected["snapshots"]
        );
    }
}

#[test]
#[ignore = "requires PNPM_BIN, Node.js and registry access"]
fn peer_consumers_keep_provider_extensions_after_configuration_changes() {
    use locksmith::{MergeContext, MergeTarget, merge};
    use std::collections::BTreeMap;
    let root = tempfile::tempdir().unwrap();
    let store = root.path().join("store");
    let prepare = |name: &str, dom: &str, upgraded: bool| {
        let dir = root.path().join(name);
        fs::create_dir_all(&dir).unwrap();
        let mut configuration = json!({"packages":[],"dedupePeers":false,
            "overrides":{"react":"18.2.0"}});
        if upgraded {
            configuration["packageExtensions"] =
                json!({"react@18.2.0":{"peerDependencies":{"is-number":"7.0.0"}}});
        }
        let manifest = json!({"name":"consumer","private":true,
            "dependencies":{"react-dom":dom,"is-number":"7.0.0"},"pnpm":configuration});
        fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
        fs::write(
            dir.join("pnpm-workspace.yaml"),
            serde_saphyr::to_string(&configuration).unwrap(),
        )
        .unwrap();
        (dir, manifest, cfg(&configuration))
    };
    let (base, _, before) = prepare("base", "18.2.0", false);
    let (ours, _, after) = prepare("ours", "18.2.0", true);
    let (theirs, _, _) = prepare("theirs", "18.3.1", false);
    let (expected, _, _) = prepare("expected", "18.3.1", true);
    let locks = [&base, &ours, &theirs, &expected].map(|dir| {
        install(dir, &store, false);
        Lockfile::parse(&fs::read_to_string(dir.join("pnpm-lock.yaml")).unwrap()).unwrap()
    });
    let (dir, manifest, _) = prepare("merged", "18.3.1", true);
    let result = merge(
        &locks[0],
        &locks[1],
        &locks[2],
        Some(&MergeContext {
            target: MergeTarget::Theirs,
            manifests: &BTreeMap::from([(".".into(), manifest)]),
            configurations: [&before, &after, &before],
            configuration: &after,
            patches: &BTreeMap::new(),
            registry: None,
        }),
    )
    .unwrap();
    assert_eq!(
        result.project().unwrap()["importers"]["."]["dependencies"]["react-dom"],
        locks[3].project().unwrap()["importers"]["."]["dependencies"]["react-dom"]
    );
    let doc = result.project().unwrap();
    let dom = doc["importers"]["."]["dependencies"]["react-dom"]["version"]
        .as_str()
        .unwrap();
    let react = doc["snapshots"][format!("react-dom@{dom}")]["dependencies"]["react"]
        .as_str()
        .unwrap();
    assert_eq!(
        doc["snapshots"][format!("react@{react}")]["dependencies"]["is-number"],
        "7.0.0"
    );
    fs::write(
        dir.join("pnpm-lock.yaml"),
        result.to_yaml(locksmith::FormatOptions::default()).unwrap(),
    )
    .unwrap();
    install(&dir, &store, true);
    let installed = Command::new("node").args(["-e", r#"
        const fs = require('node:fs');
        const {createRequire} = require('node:module');
        const dom = createRequire(fs.realpathSync(process.argv[1] + '/node_modules/react-dom/package.json'));
        const react = createRequire(dom.resolve('react/package.json'));
        console.log(JSON.stringify([dom('react/package.json').version, react('is-number/package.json').version]));
    "#]).arg(&dir).output().unwrap();
    assert!(
        installed.status.success(),
        "{}",
        String::from_utf8_lossy(&installed.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&installed.stdout).unwrap(),
        json!(["18.2.0", "7.0.0"])
    );
}

#[test]
#[ignore = "requires PNPM_BIN, Node.js and registry access"]
fn unrelated_package_extensions_preserve_both_branches_changes() {
    use locksmith::{MergeContext, MergeTarget, merge};
    use std::collections::BTreeMap;
    let root = tempfile::tempdir().unwrap();
    let store = root.path().join("store");
    let before = json!({"packages":["packages/*"]});
    let after = json!({"packages":["packages/*"],"packageExtensions":{"is-odd@3":{"dependencies":{"is-buffer":"2.0.5"}}}});
    let prepare = |name: &str, number: &str, config: &Value| {
        let dir = root.path().join(name);
        fs::create_dir_all(&dir).unwrap();
        let manifest = json!({"name":"extension-test","private":true,"pnpm":config,"dependencies":{"is-number":number,"is-odd":"3.0.1"}});
        fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
        fs::write(
            dir.join("pnpm-workspace.yaml"),
            serde_saphyr::to_string(config).unwrap(),
        )
        .unwrap();
        (dir, manifest)
    };
    let mut locks = Vec::new();
    for (name, number, config) in [
        ("base", "6.0.0", &before),
        ("ours", "7.0.0", &before),
        ("theirs", "6.0.0", &after),
    ] {
        let (dir, _) = prepare(name, number, config);
        install(&dir, &store, false);
        locks.push(
            Lockfile::parse(&fs::read_to_string(dir.join("pnpm-lock.yaml")).unwrap()).unwrap(),
        );
    }
    let (dir, manifest) = prepare("merged", "7.0.0", &after);
    let manifests = BTreeMap::from([(".".into(), manifest)]);
    let patches = BTreeMap::new();
    let result = merge(
        &locks[0],
        &locks[1],
        &locks[2],
        Some(&MergeContext {
            target: MergeTarget::Theirs,
            manifests: &manifests,
            configurations: [&cfg(&before), &cfg(&before), &cfg(&after)],
            configuration: &cfg(&after),
            patches: &patches,
            registry: None,
        }),
    )
    .unwrap();
    let rendered = result.to_yaml(locksmith::FormatOptions::default()).unwrap();
    fs::write(dir.join("pnpm-lock.yaml"), &rendered).unwrap();
    install(&dir, &store, true);
    assert_eq!(
        fs::read_to_string(dir.join("pnpm-lock.yaml")).unwrap(),
        rendered
    );
    let installed = Command::new("node").current_dir(&dir).args(["-e", "const r=require('module').createRequire(require.resolve('is-odd')); console.log(JSON.stringify([require('is-number/package.json').version,r('is-buffer/package.json').version]))"]).output().unwrap();
    assert!(
        installed.status.success(),
        "{}",
        String::from_utf8_lossy(&installed.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&installed.stdout).unwrap(),
        json!(["7.0.0", "2.0.5"])
    );
}

#[test]
#[ignore = "requires PNPM_BIN"]
fn independently_added_package_extensions_pass_frozen_install() {
    use locksmith::{MergeContext, MergeTarget, merge};
    use std::collections::BTreeMap;
    let root = tempfile::tempdir().unwrap();
    let store = root.path().join("store");
    let before = json!({"packages":["packages/*"],"packageExtensions":{"unused@1":{"peerDependencies":{"a":"^1"}}}});
    let mut ours = before.clone();
    ours["packageExtensions"]["unused@2"] = json!({"peerDependenciesMeta":{"b":{"optional":true}}});
    let mut theirs = before.clone();
    theirs["packageExtensions"]["other@1"] = json!({"dependencies":{"c":"2"}});
    let mut final_config = ours.clone();
    final_config["packageExtensions"]["other@1"] = theirs["packageExtensions"]["other@1"].clone();
    let prepare = |name: &str, config: &Value| {
        let dir = root.path().join(name);
        fs::create_dir_all(&dir).unwrap();
        let manifest = json!({"private":true,"pnpm":config});
        fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
        fs::write(
            dir.join("pnpm-workspace.yaml"),
            serde_saphyr::to_string(config).unwrap(),
        )
        .unwrap();
        (dir, manifest)
    };
    let mut locks = Vec::new();
    for (name, config) in [("base", &before), ("ours", &ours), ("theirs", &theirs)] {
        let (dir, _) = prepare(name, config);
        install(&dir, &store, false);
        locks.push(
            Lockfile::parse(&fs::read_to_string(dir.join("pnpm-lock.yaml")).unwrap()).unwrap(),
        );
    }
    let (dir, manifest) = prepare("merged", &final_config);
    let manifests = BTreeMap::from([(".".into(), manifest)]);
    let patches = BTreeMap::new();
    let output = merge(
        &locks[0],
        &locks[1],
        &locks[2],
        Some(&MergeContext {
            target: MergeTarget::Theirs,
            manifests: &manifests,
            configurations: [&cfg(&before), &cfg(&ours), &cfg(&theirs)],
            configuration: &cfg(&final_config),
            patches: &patches,
            registry: None,
        }),
    )
    .unwrap();
    fs::write(
        dir.join("pnpm-lock.yaml"),
        output.to_yaml(locksmith::FormatOptions::default()).unwrap(),
    )
    .unwrap();
    install(&dir, &store, true);
}

#[test]
#[ignore = "requires PNPM_BIN and registry access"]
fn added_extensions_match_fresh_resolution_with_transitive_peers() {
    use locksmith::{MergeContext, MergeTarget, merge};
    use std::collections::BTreeMap;
    let root = tempfile::tempdir().unwrap();
    let store = root.path().join("store");
    for group in ["dependencies", "optionalDependencies"] {
        let before = json!({"packages":[],"packageExtensions":{"unused-locksmith-package":{"dependencies":{"is-number":"6.0.0"}}}});
        let mut after = before.clone();
        after["packageExtensions"]["is-number@6.0.0"] = json!({group:{"react-dom":"18.2.0"}});
        let prepare = |name: &str, parent: bool, react: &str, configuration: &Value| {
            let dir = root.path().join(format!("{group}-{name}"));
            fs::create_dir_all(&dir).unwrap();
            let mut manifest = json!({"name":"extension-composition-test","private":true,"dependencies":{"react":react},"pnpm":configuration});
            if parent {
                manifest["dependencies"]["is-number"] = json!("6.0.0");
            } else {
                manifest["dependencies"]["react-dom"] = json!("18.2.0");
            }
            fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
            fs::write(
                dir.join("pnpm-workspace.yaml"),
                serde_saphyr::to_string(configuration).unwrap(),
            )
            .unwrap();
            (dir, manifest, cfg(configuration))
        };
        let (base, _, old) = prepare("base", true, "18.2.0", &before);
        let (ours, _, _) = prepare("ours", true, "18.3.1", &before);
        let (theirs, _, final_config) = prepare("theirs", false, "18.2.0", &after);
        let (native, _, _) = prepare("native", true, "18.3.1", &after);
        let locks = [&base, &ours, &theirs, &native].map(|dir| {
            install(dir, &store, false);
            Lockfile::parse(&fs::read_to_string(dir.join("pnpm-lock.yaml")).unwrap()).unwrap()
        });
        let (dir, manifest, _) = prepare("merged", true, "18.3.1", &after);
        let output = merge(
            &locks[0],
            &locks[1],
            &locks[2],
            Some(&MergeContext {
                target: MergeTarget::Ours,
                manifests: &BTreeMap::from([(".".into(), manifest)]),
                configurations: [&old, &old, &final_config],
                configuration: &final_config,
                patches: &BTreeMap::new(),
                registry: None,
            }),
        )
        .unwrap();
        let expected = locks[3].project().unwrap();
        for section in [
            "packageExtensionsChecksum",
            "importers",
            "packages",
            "snapshots",
        ] {
            assert_eq!(
                output.project().unwrap()[section],
                expected[section],
                "{section}, {group}"
            );
        }
        fs::write(
            dir.join("pnpm-lock.yaml"),
            output.to_yaml(locksmith::FormatOptions::default()).unwrap(),
        )
        .unwrap();
        install(&dir, &store, true);
        let parent = fs::canonicalize(dir.join("node_modules/is-number")).unwrap();
        let dom = fs::canonicalize(parent.parent().unwrap().join("react-dom")).unwrap();
        let provider: Value = serde_json::from_str(
            &fs::read_to_string(dom.parent().unwrap().join("react/package.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(provider["version"], "18.3.1");
    }
}

#[test]
#[ignore = "requires PNPM_BIN and registry access"]
fn added_extensions_replace_enclosing_peers_with_local_providers() {
    use locksmith::{MergeContext, MergeTarget, merge};
    use std::collections::BTreeMap;
    let root = tempfile::tempdir().unwrap();
    let store = root.path().join("store");
    let before = json!({"packages":[],"packageExtensions":{"is-number@6.0.0":{"dependencies":{"react-dom":"18.2.0"}}}});
    let mut after = before.clone();
    after["packageExtensions"]["is-number@6.0.0"]["dependencies"]["react"] = json!("18.3.1");
    let prepare = |name: &str, parent: bool, configuration: &Value| {
        let dir = root.path().join(name);
        fs::create_dir_all(&dir).unwrap();
        let mut manifest = json!({"name":"extension-provider-test","private":true,"dependencies":{"react":if parent {"18.2.0"} else {"18.3.1"}},"pnpm":configuration});
        if parent {
            manifest["dependencies"]["is-number"] = json!("6.0.0");
        } else {
            manifest["dependencies"]["react-dom"] = json!("18.2.0");
        }
        fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
        fs::write(
            dir.join("pnpm-workspace.yaml"),
            serde_saphyr::to_string(configuration).unwrap(),
        )
        .unwrap();
        (dir, manifest, cfg(configuration))
    };
    let (base, _, old) = prepare("base", true, &before);
    let (donor, _, final_config) = prepare("donor", false, &after);
    let (native, _, _) = prepare("native", true, &after);
    let locks = [&base, &donor, &native].map(|dir| {
        install(dir, &store, false);
        Lockfile::parse(&fs::read_to_string(dir.join("pnpm-lock.yaml")).unwrap()).unwrap()
    });
    let (dir, manifest, _) = prepare("merged", true, &after);
    let output = merge(
        &locks[0],
        &locks[0],
        &locks[1],
        Some(&MergeContext {
            target: MergeTarget::Ours,
            manifests: &BTreeMap::from([(".".into(), manifest)]),
            configurations: [&old, &old, &final_config],
            configuration: &final_config,
            patches: &BTreeMap::new(),
            registry: None,
        }),
    )
    .unwrap();
    for section in [
        "packageExtensionsChecksum",
        "importers",
        "packages",
        "snapshots",
    ] {
        assert_eq!(
            output.project().unwrap()[section],
            locks[2].project().unwrap()[section],
            "{section}"
        );
    }
    fs::write(
        dir.join("pnpm-lock.yaml"),
        output.to_yaml(locksmith::FormatOptions::default()).unwrap(),
    )
    .unwrap();
    install(&dir, &store, true);
    let parent = fs::canonicalize(dir.join("node_modules/is-number")).unwrap();
    let dom = fs::canonicalize(parent.parent().unwrap().join("react-dom")).unwrap();
    let provider: Value = serde_json::from_str(
        &fs::read_to_string(dom.parent().unwrap().join("react/package.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(provider["version"], "18.3.1");
}

#[test]
#[ignore = "requires PNPM_BIN and registry access"]
fn removed_overrides_recover_extensions_before_rebinding_new_peers() {
    use locksmith::{MergeContext, MergeTarget, merge};
    use std::collections::BTreeMap;
    let root = tempfile::tempdir().unwrap();
    let store = root.path().join("store");
    let before = json!({"packages":[],"packageExtensions":{"is-number@6.0.0":{"dependencies":{"react-dom":"18.2.0"}}},"overrides":{"is-number>react-dom":"18.3.1"}});
    let mut after = before.clone();
    after.as_object_mut().unwrap().remove("overrides");
    let prepare = |name: &str, configuration: &Value, witness: bool| {
        let dir = root.path().join(name);
        fs::create_dir_all(&dir).unwrap();
        let mut manifest = json!({"name":"extension-declaration-test","private":true,"dependencies":{"is-number":"6.0.0","react":"18.3.1"},"pnpm":configuration});
        if witness {
            manifest["dependencies"]["react-dom"] = json!("18.2.0");
        }
        fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
        fs::write(
            dir.join("pnpm-workspace.yaml"),
            serde_saphyr::to_string(configuration).unwrap(),
        )
        .unwrap();
        (dir, manifest, cfg(configuration))
    };
    let (ours, _, old) = prepare("ours", &before, false);
    let (theirs, _, witness) = prepare("theirs", &json!({"packages":[]}), true);
    let (native, _, final_config) = prepare("native", &after, false);
    let locks = [&ours, &theirs, &native].map(|dir| {
        install(dir, &store, false);
        Lockfile::parse(&fs::read_to_string(dir.join("pnpm-lock.yaml")).unwrap()).unwrap()
    });
    let (dir, manifest, _) = prepare("merged", &after, false);
    let result = merge(
        &locks[0],
        &locks[0],
        &locks[1],
        Some(&MergeContext {
            target: MergeTarget::Ours,
            manifests: &BTreeMap::from([(".".into(), manifest)]),
            configurations: [&old, &old, &witness],
            configuration: &final_config,
            patches: &BTreeMap::new(),
            registry: None,
        }),
    )
    .unwrap();
    for section in [
        "packageExtensionsChecksum",
        "importers",
        "packages",
        "snapshots",
    ] {
        assert_eq!(
            result.project().unwrap()[section],
            locks[2].project().unwrap()[section],
            "{section}"
        );
    }
    fs::write(
        dir.join("pnpm-lock.yaml"),
        result.to_yaml(locksmith::FormatOptions::default()).unwrap(),
    )
    .unwrap();
    install(&dir, &store, true);
    let parent = fs::canonicalize(dir.join("node_modules/is-number")).unwrap();
    let dom = fs::canonicalize(parent.parent().unwrap().join("react-dom")).unwrap();
    let package: Value =
        serde_json::from_str(&fs::read_to_string(dom.join("package.json")).unwrap()).unwrap();
    let provider: Value = serde_json::from_str(
        &fs::read_to_string(dom.parent().unwrap().join("react/package.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(package["version"], "18.2.0");
    assert_eq!(provider["version"], "18.3.1");
}

#[test]
#[ignore = "requires PNPM_BIN and loopback registry"]
fn duplicate_extension_additions_follow_the_verified_native_role() {
    use super::generated_installs::{native_install, with_registry};
    use locksmith::{
        LockfileError, MergeContext, MergeTarget, RegistryMetadata, RegistryRequest, merge,
    };
    use std::collections::BTreeMap;

    if super::pnpm_version() < &"12.17.0".parse().unwrap() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let host = json!({"name":"host","version":"1.0.0"});
    with_registry(
        vec![
            host.clone(),
            json!({"name":"leaf","version":"1.0.0"}),
            json!({"name":"leaf","version":"2.0.0"}),
        ],
        root.path(),
        |registry| {
            let base_manifest = json!({"name":"fixture","private":true,
            "dependencies":{"one":"npm:leaf@1.0.0","two":"npm:leaf@2.0.0"}});
            let mut final_manifest = base_manifest.clone();
            final_manifest["dependencies"]["host"] = json!("1.0.0");
            for ignored in [false, true] {
                let mut before = json!({"packages":[],"minimumReleaseAge":0});
                if ignored {
                    before["ignoredOptionalDependencies"] = json!(["leaf"]);
                }
                let mut after = before.clone();
                after["packageExtensions"] = json!({"host":{"dependencies":{"leaf":"1.0.0"},
                    "optionalDependencies":{"leaf":"2.0.0"}}});
                let install = |id: &str, manifest: &Value, config: &Value| {
                    let dir = root.path().join(format!("{ignored}-{id}"));
                    fs::create_dir(&dir).unwrap();
                    fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
                    fs::write(dir.join("pnpm-workspace.yaml"), config.to_string()).unwrap();
                    native_install(&dir, &root.path().join("store"), registry, false)
                };
                let base = install("base", &base_manifest, &before);
                let ours = install("ours", &base_manifest, &after);
                let theirs = install("theirs", &final_manifest, &before);
                let native = install("native", &final_manifest, &after);
                let before = cfg(&before);
                let after = cfg(&after);
                let manifests = BTreeMap::from([(".".into(), final_manifest.clone())]);
                let patches = BTreeMap::new();
                let context = MergeContext {
                    target: MergeTarget::Ours,
                    manifests: &manifests,
                    configurations: [&before, &after, &before],
                    configuration: &after,
                    patches: &patches,
                    registry: None,
                };
                let error = merge(&base, &ours, &theirs, Some(&context)).unwrap_err();
                let LockfileError::ResolutionRequired {
                    request: Some(request),
                    ..
                } = error
                else {
                    panic!("missing host publication: {error}")
                };
                assert_eq!(
                    *request,
                    RegistryRequest::Manifest {
                        name: "host".into(),
                        version: "1.0.0".into()
                    }
                );
                let mut published = host.clone();
                published["dist"] = json!({"integrity":theirs.project().unwrap()["packages"]["host@1.0.0"]["resolution"]["integrity"],
                "tarball":format!("{registry}/host/-/host-1.0.0.tgz")});
                let mut evidence = RegistryMetadata::default();
                evidence
                    .insert(&request, published, registry, false)
                    .unwrap();
                let merged = merge(
                    &base,
                    &ours,
                    &theirs,
                    Some(&MergeContext {
                        registry: Some(&evidence),
                        ..context
                    }),
                )
                .unwrap();
                assert_eq!(merged.project(), native.project());
            }
        },
    );
}
