use super::{cfg, install, override_tie_break};
use locksmith::{Lockfile, LockfileError};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

#[test]
#[ignore = "requires PNPM_BIN and registry access"]
fn changed_peer_overrides_match_fresh_resolution() {
    use locksmith::{MergeContext, MergeTarget, merge};
    use std::collections::BTreeMap;
    for explicit_provider in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let store = root.path().join("store");
        let prepare = |name: &str, dom: &str, react: &str| {
            let dir = root.path().join(name);
            fs::create_dir_all(&dir).unwrap();
            let configuration =
                json!({"packages":[],"dedupePeers":false,"overrides":{"react-dom>react":react}});
            let mut manifest = json!({"name":"consumer","private":true,"dependencies":{"react-dom":dom},"pnpm":configuration});
            if explicit_provider {
                manifest["dependencies"]["react"] = json!("18.2.0");
            }
            fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
            fs::write(
                dir.join("pnpm-workspace.yaml"),
                serde_saphyr::to_string(&configuration).unwrap(),
            )
            .unwrap();
            (dir, manifest, cfg(&configuration))
        };
        let (base, _, before) = prepare("base", "18.2.0", "18.2.0");
        let (ours, _, after) = prepare("ours", "18.2.0", "18.3.1");
        let (theirs, _, _) = prepare("theirs", "18.3.1", "18.2.0");
        let (expected, _, _) = prepare("expected", "18.3.1", "18.3.1");
        let locks = [&base, &ours, &theirs, &expected].map(|dir| {
            install(dir, &store, false);
            Lockfile::parse(&fs::read_to_string(dir.join("pnpm-lock.yaml")).unwrap()).unwrap()
        });
        let (dir, manifest, _) = prepare("merged", "18.3.1", "18.3.1");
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
        for section in ["importers", "packages", "snapshots"] {
            assert_eq!(
                result.project().unwrap()[section],
                locks[3].project().unwrap()[section],
                "{section}, explicit provider: {explicit_provider}"
            );
        }
        fs::write(
            dir.join("pnpm-lock.yaml"),
            result.to_yaml(locksmith::FormatOptions::default()).unwrap(),
        )
        .unwrap();
        install(&dir, &store, true);
    }
}

#[test]
#[ignore = "requires PNPM_BIN and registry access"]
fn generated_override_specifiers_match_raw_manifests() {
    use locksmith::{ManifestChange, converge};
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("workspace");
    fs::create_dir(&dir).unwrap();
    // pnpm 11+ reads this configuration from pnpm-workspace.yaml; older
    // versions also accept the identical package.json pnpm setting below.
    fs::write(
        dir.join("pnpm-workspace.yaml"),
        "packages:\n  - .\noverrides:\n  is-number: 7.0.0\n",
    )
    .unwrap();
    let before = json!({"name":"override-test","private":true,"dependencies":{"is-number":"6.0.0"},"pnpm":{"overrides":{"is-number":"7.0.0"}}});
    let mut after = before.clone();
    after["dependencies"]["is-odd"] = json!("3.0.1");
    fs::write(dir.join("package.json"), before.to_string()).unwrap();
    install(&dir, &root.path().join("store"), false);
    let baseline =
        Lockfile::parse(&fs::read_to_string(dir.join("pnpm-lock.yaml")).unwrap()).unwrap();
    fs::write(dir.join("package.json"), after.to_string()).unwrap();
    install(&dir, &root.path().join("store"), false);
    let candidate =
        Lockfile::parse(&fs::read_to_string(dir.join("pnpm-lock.yaml")).unwrap()).unwrap();
    let output = converge(
        &baseline,
        &candidate,
        &[ManifestChange {
            importer: ".",
            before: Some(&before),
            after: Some(&after),
        }],
        locksmith::ConvergeOptions {
            baseline_configuration: None,
            configuration: Some(&locksmith::WorkspaceConfig {
                override_tie_break: override_tie_break(),
                ..Default::default()
            }),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        output.project().unwrap()["importers"]["."]["dependencies"]["is-number"]["specifier"],
        "7.0.0"
    );
    fs::write(
        dir.join("pnpm-lock.yaml"),
        output.to_yaml(locksmith::FormatOptions::default()).unwrap(),
    )
    .unwrap();
    install(&dir, &root.path().join("store"), true);
}

#[test]
#[ignore = "requires PNPM_BIN and registry access"]
fn generated_override_upgrade_and_new_consumer_require_resolution() {
    let root = tempfile::tempdir().unwrap();
    let generate = |name: &str, version: &str, add_consumer: bool| {
        let dir = root.path().join(name);
        fs::create_dir(&dir).unwrap();
        fs::write(
            dir.join("pnpm-workspace.yaml"),
            format!("packages:\n  - packages/*\noverrides:\n  is-number: {version}\n"),
        )
        .unwrap();
        fs::write(
            dir.join("package.json"),
            json!({"name":"override-merge-test","private":true,
                "dependencies":{"is-number":"*"},
                "pnpm":{"overrides":{"is-number":version}}})
            .to_string(),
        )
        .unwrap();
        if add_consumer {
            fs::create_dir_all(dir.join("packages/app")).unwrap();
            fs::write(
                dir.join("packages/app/package.json"),
                json!({"name":"new-consumer","private":true,"dependencies":{"is-number":"*"}})
                    .to_string(),
            )
            .unwrap();
        }
        install(&dir, &root.path().join("store"), false);
        let lock =
            Lockfile::parse(&fs::read_to_string(dir.join("pnpm-lock.yaml")).unwrap()).unwrap();
        lock.validate(locksmith::ValidateOptions::default())
            .unwrap();
        lock
    };
    let base = generate("base", "6.0.0", false);
    let ours = generate("ours", "7.0.0", false);
    let theirs = generate("theirs", "6.0.0", true);
    assert!(matches!(
        locksmith::merge(&base, &ours, &theirs, None),
        Err(LockfileError::InvalidGraph(_))
    ));
}

#[test]
#[ignore = "requires PNPM_BIN and registry access"]
fn reordered_overrides_merge_without_a_frozen_install_rewrite() {
    use locksmith::{MergeContext, MergeTarget, merge};
    use std::collections::BTreeMap;
    let root = tempfile::tempdir().unwrap();
    let store = root.path().join("store");
    let before = json!({"packages":["packages/*"],"overrides":{"is-number@^7":"5.0.0","is-number@7":"6.0.0"}});
    let after = json!({"packages":["packages/*"],"overrides":{"is-number@7":"6.0.0","is-number@^7":"5.0.0"}});
    let prepare = |name: &str, config: &Value| {
        let dir = root.path().join(name);
        fs::create_dir_all(&dir).unwrap();
        let manifest = json!({"private":true,"dependencies":{"is-number":"^7.0.0"},"pnpm":config});
        fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
        fs::write(
            dir.join("pnpm-workspace.yaml"),
            serde_saphyr::to_string(config).unwrap(),
        )
        .unwrap();
        (dir, manifest)
    };
    let (base_dir, _) = prepare("base", &before);
    let (ours_dir, _) = prepare("ours", &after);
    install(&base_dir, &store, false);
    install(&ours_dir, &store, false);
    let base =
        Lockfile::parse(&fs::read_to_string(base_dir.join("pnpm-lock.yaml")).unwrap()).unwrap();
    let ours =
        Lockfile::parse(&fs::read_to_string(ours_dir.join("pnpm-lock.yaml")).unwrap()).unwrap();
    let (base_version, ours_version) = match override_tie_break() {
        locksmith::OverrideTieBreak::Last => ("6.0.0", "5.0.0"),
        locksmith::OverrideTieBreak::First => ("5.0.0", "6.0.0"),
        other => panic!("unexpected override tie break: {other:?}"),
    };
    assert_eq!(
        base.project().unwrap()["importers"]["."]["dependencies"]["is-number"]["version"],
        base_version
    );
    assert_eq!(
        ours.project().unwrap()["importers"]["."]["dependencies"]["is-number"]["version"],
        ours_version
    );
    let (dir, manifest) = prepare("merged", &after);
    for (left, right) in [(&base, &ours), (&ours, &base)] {
        let plain = merge(&base, left, right, None)
            .unwrap()
            .to_yaml(locksmith::FormatOptions::default())
            .unwrap();
        assert_eq!(
            plain,
            ours.to_yaml(locksmith::FormatOptions::default()).unwrap()
        );
        fs::write(dir.join("pnpm-lock.yaml"), plain).unwrap();
        install(&dir, &store, true);
    }
    let converged = locksmith::converge(
        &ours,
        &ours,
        &[locksmith::ManifestChange {
            importer: ".",
            before: Some(&manifest),
            after: Some(&manifest),
        }],
        locksmith::ConvergeOptions {
            baseline_configuration: None,
            configuration: Some(&locksmith::WorkspaceConfig {
                override_tie_break: override_tie_break(),
                ..Default::default()
            }),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        converged
            .to_yaml(locksmith::FormatOptions::default())
            .unwrap(),
        ours.to_yaml(locksmith::FormatOptions::default()).unwrap()
    );
    let manifests = BTreeMap::from([(".".into(), manifest)]);
    let patches = BTreeMap::new();
    let output = merge(
        &base,
        &ours,
        &base,
        Some(&MergeContext {
            target: MergeTarget::Theirs,
            manifests: &manifests,
            configurations: [&cfg(&before), &cfg(&after), &cfg(&before)],
            configuration: &cfg(&after),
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
fn override_upgrade_introduces_a_transitive_peer_under_the_final_provider() {
    use locksmith::{MergeContext, MergeTarget, merge};
    use std::collections::BTreeMap;
    let root = tempfile::tempdir().unwrap();
    let store = root.path().join("store");
    let prepare = |name: &str, types: &str, zustand: &str| {
        let dir = root.path().join(name);
        fs::create_dir_all(&dir).unwrap();
        let config = json!({"packages":["packages/*"],"overrides":{"zustand":zustand}});
        let manifest = json!({"private":true,"dependencies":{
            "@textea/json-viewer":"3.0.0","@types/react":types,"immer":"10.1.1",
            "@emotion/react":"11.14.0","@emotion/styled":"11.14.0","@mui/material":"5.16.11",
            "react":"18.2.0","react-dom":"18.2.0"
        },"pnpm":config});
        fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
        fs::write(
            dir.join("pnpm-workspace.yaml"),
            serde_saphyr::to_string(&config).unwrap(),
        )
        .unwrap();
        (dir, manifest, cfg(&config))
    };
    let (base_dir, _, before) = prepare("base", "18.0.26", "4.3.8");
    let (ours_dir, _, after) = prepare("ours", "18.0.26", "4.5.7");
    let (theirs_dir, _, _) = prepare("theirs", "18.2.0", "4.3.8");
    let (expected_dir, _, _) = prepare("expected", "18.2.0", "4.5.7");
    let locks = [&base_dir, &ours_dir, &theirs_dir, &expected_dir].map(|dir| {
        install(dir, &store, false);
        Lockfile::parse(&fs::read_to_string(dir.join("pnpm-lock.yaml")).unwrap()).unwrap()
    });
    let (dir, manifest, _) = prepare("merged", "18.2.0", "4.5.7");
    let manifests = BTreeMap::from([(".".into(), manifest)]);
    let patches = BTreeMap::new();
    let output = merge(
        &locks[0],
        &locks[1],
        &locks[2],
        Some(&MergeContext {
            target: MergeTarget::Theirs,
            manifests: &manifests,
            configurations: [&before, &after, &before],
            configuration: &after,
            patches: &patches,
            registry: None,
        }),
    )
    .unwrap();
    let expected = locks[3].project().unwrap();
    let expected_version =
        expected["importers"]["."]["dependencies"]["@textea/json-viewer"]["version"]
            .as_str()
            .unwrap();
    let data = output.project().unwrap();
    assert_eq!(
        data["importers"]["."]["dependencies"]["@textea/json-viewer"]["version"],
        expected_version
    );
    let parent = format!("@textea/json-viewer@{expected_version}");
    assert_eq!(data["snapshots"][&parent], expected["snapshots"][&parent]);
    let child = format!(
        "zustand@{}",
        expected["snapshots"][&parent]["dependencies"]["zustand"]
            .as_str()
            .unwrap()
    );
    assert_eq!(data["snapshots"][&child], expected["snapshots"][&child]);
    fs::write(
        dir.join("pnpm-lock.yaml"),
        output.to_yaml(locksmith::FormatOptions::default()).unwrap(),
    )
    .unwrap();
    install(&dir, &store, true);
}

#[test]
#[ignore = "requires PNPM_BIN and registry access"]
fn new_override_peers_propagate_through_an_injected_workspace_without_a_parent_witness() {
    use locksmith::{MergeContext, MergeTarget, merge};
    use std::collections::BTreeMap;
    let root = tempfile::tempdir().unwrap();
    let store = root.path().join("store");
    let prepare = |name: &str, types: &str, zustand: &str, wrapper: bool| {
        let dir = root.path().join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(".npmrc"), "dedupe-injected-deps=false\n").unwrap();
        let config = json!({"packages":["packages/*"],"dedupeInjectedDeps":false,"overrides":{"zustand":zustand}});
        let mut manifest = json!({"private":true,"dependencies":{
            "@types/react":types,"immer":"10.1.1",
            "@emotion/react":"11.14.0","@emotion/styled":"11.14.0","@mui/material":"5.16.11",
            "react":"18.2.0","react-dom":"18.2.0"
        },"pnpm":config});
        let mut manifests = BTreeMap::new();
        if wrapper {
            manifest["dependencies"]["locksmith-wrapper"] = json!("workspace:*");
            manifest["dependenciesMeta"] = json!({"locksmith-wrapper":{"injected":true}});
            let package = json!({"name":"locksmith-wrapper","version":"1.0.0","dependencies":{"@textea/json-viewer":"3.0.0"}});
            fs::create_dir_all(dir.join("packages/wrapper")).unwrap();
            fs::write(
                dir.join("packages/wrapper/package.json"),
                package.to_string(),
            )
            .unwrap();
            manifests.insert("packages/wrapper".into(), package);
        } else {
            manifest["dependencies"]["zustand"] = json!(zustand);
        }
        fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
        fs::write(
            dir.join("pnpm-workspace.yaml"),
            serde_saphyr::to_string(&config).unwrap(),
        )
        .unwrap();
        manifests.insert(".".into(), manifest);
        (dir, manifests, cfg(&config))
    };
    let (base_dir, _, before) = prepare("base", "18.0.26", "4.3.8", true);
    let (ours_dir, _, after) = prepare("ours", "18.0.26", "4.5.7", false);
    let (theirs_dir, _, _) = prepare("theirs", "18.2.0", "4.3.8", true);
    let (expected_dir, _, _) = prepare("expected", "18.2.0", "4.5.7", true);
    let locks = [&base_dir, &ours_dir, &theirs_dir, &expected_dir].map(|dir| {
        install(dir, &store, false);
        Lockfile::parse(&fs::read_to_string(dir.join("pnpm-lock.yaml")).unwrap()).unwrap()
    });
    let (dir, manifests, _) = prepare("merged", "18.2.0", "4.5.7", true);
    let patches = BTreeMap::new();
    let output = merge(
        &locks[0],
        &locks[1],
        &locks[2],
        Some(&MergeContext {
            target: MergeTarget::Theirs,
            manifests: &manifests,
            configurations: [&before, &after, &before],
            configuration: &after,
            patches: &patches,
            registry: None,
        }),
    )
    .unwrap();
    let expected = locks[3].project().unwrap();
    let actual = output.project().unwrap();
    let version = expected["importers"]["."]["dependencies"]["locksmith-wrapper"]["version"]
        .as_str()
        .unwrap();
    assert_eq!(
        actual["importers"]["."]["dependencies"]["locksmith-wrapper"]["version"],
        version
    );
    let wrapper = format!("locksmith-wrapper@{version}");
    let wrapper = expected["snapshots"]
        .as_object()
        .unwrap()
        .get_key_value(&wrapper)
        .or_else(|| {
            expected["snapshots"]
                .as_object()
                .unwrap()
                .get_key_value(version)
        })
        .unwrap_or_else(|| {
            panic!(
                "injected workspace snapshot for {version}: {:?}",
                expected["snapshots"]
                    .as_object()
                    .unwrap()
                    .keys()
                    .filter(|key| key.contains("wrapper"))
                    .collect::<Vec<_>>()
            )
        })
        .0;
    assert_eq!(actual["snapshots"][wrapper], expected["snapshots"][wrapper]);
    let parent = format!(
        "@textea/json-viewer@{}",
        expected["snapshots"][wrapper]["dependencies"]["@textea/json-viewer"]
            .as_str()
            .unwrap()
    );
    assert_eq!(actual["snapshots"][&parent], expected["snapshots"][&parent]);
    let child = format!(
        "zustand@{}",
        expected["snapshots"][&parent]["dependencies"]["zustand"]
            .as_str()
            .unwrap()
    );
    assert_eq!(actual["snapshots"][&child], expected["snapshots"][&child]);
    fs::write(
        dir.join("pnpm-lock.yaml"),
        output.to_yaml(locksmith::FormatOptions::default()).unwrap(),
    )
    .unwrap();
    install(&dir, &store, true);
}

#[test]
#[ignore = "requires PNPM_BIN and registry access"]
fn catalog_range_overrides_and_publish_directory_match_a_fresh_install() {
    use locksmith::{
        ConvergeOptions, ManifestChange, MergeContext, MergeTarget, RepairContext, converge, merge,
        repair,
    };
    use std::collections::BTreeMap;

    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("workspace");
    let store = root.path().join("store");
    let settings = json!({
        "packages": ["apps/*"],
        "catalog": {"is-number":"^7"},
        "catalogs": {"legacy":{"is-number":"^5"}, "current":{"is-number":"^7"}},
        "overrides": {"is-number@7":"6.0.0"}
    });
    let mut manifests = BTreeMap::from([(
        ".".to_owned(),
        json!({"name":"root","private":true,"pnpm":{"overrides":settings["overrides"]}}),
    )]);
    for (name, specifier, publish) in [
        (
            "editor",
            "catalog:",
            json!({"directory":"dist","linkDirectory":false}),
        ),
        (
            "reader",
            "catalog:legacy",
            json!({"directory":"dist","linkDirectory":true}),
        ),
        ("viewer", "catalog:current", json!({"linkDirectory":false})),
    ] {
        manifests.insert(
            format!("apps/{name}"),
            json!({"name":name,"dependencies":{"is-number":specifier},"publishConfig":publish}),
        );
    }
    manifests.get_mut("apps/reader").unwrap()["dependencies"]["reader"] = json!("workspace:*");
    let viewer = &mut manifests.get_mut("apps/viewer").unwrap()["dependencies"];
    viewer["reader"] = json!("workspace:*");
    viewer["relative"] = json!("workspace:../reader");
    viewer["literal"] = json!("link:../reader");
    let snapshot = |path: &Path, projects: &BTreeMap<String, Value>| {
        fs::create_dir(path).unwrap();
        for (id, manifest) in projects {
            fs::create_dir_all(path.join(id)).unwrap();
            fs::write(path.join(id).join("package.json"), manifest.to_string()).unwrap();
        }
        fs::write(
            path.join("pnpm-workspace.yaml"),
            serde_saphyr::to_string(&settings).unwrap(),
        )
        .unwrap();
        install(path, &store, false);
        fs::read_to_string(path.join("pnpm-lock.yaml")).unwrap()
    };
    let mut previous = manifests.clone();
    previous.get_mut("apps/editor").unwrap()["publishConfig"]["linkDirectory"] = json!(true);
    previous.get_mut("apps/reader").unwrap()["publishConfig"]["linkDirectory"] = json!(false);
    let stale = snapshot(&root.path().join("before"), &previous);
    let native = snapshot(&dir, &manifests);
    let expected = Lockfile::parse(&native).unwrap();
    let config = cfg(&settings);
    let patches = BTreeMap::new();
    let context = RepairContext {
        manifests: &manifests,
        configuration: &config,
        patches: &patches,
        parents: &[],
        registry: None,
        no_orphans: false,
    };
    assert_eq!(
        repair(&native, &context)
            .unwrap()
            .to_yaml(locksmith::FormatOptions::default())
            .unwrap(),
        native
    );
    let prior = Lockfile::parse(&stale).unwrap();
    let merged = merge(
        &prior,
        &prior,
        &prior,
        Some(&MergeContext {
            target: MergeTarget::Ours,
            manifests: &manifests,
            configurations: [&config; 3],
            configuration: &config,
            patches: &patches,
            registry: None,
        }),
    )
    .unwrap();
    let repaired = repair(&stale, &context).unwrap();
    let changes = manifests
        .iter()
        .map(|(id, manifest)| ManifestChange {
            importer: id,
            before: previous.get(id),
            after: Some(manifest),
        })
        .collect::<Vec<_>>();
    let converged = converge(
        &prior,
        &expected,
        &changes,
        ConvergeOptions {
            baseline_configuration: Some(&config),
            configuration: Some(&config),
            ..Default::default()
        },
    )
    .unwrap();
    for lock in [merged, repaired, converged] {
        assert!(
            lock.dependency_closure("apps/viewer")
                .unwrap()
                .importers
                .contains("apps/reader")
        );
        for field in ["importers", "catalogs"] {
            assert_eq!(
                lock.project().unwrap()[field],
                expected.project().unwrap()[field]
            );
        }
        fs::write(
            dir.join("pnpm-lock.yaml"),
            lock.to_yaml(locksmith::FormatOptions::default()).unwrap(),
        )
        .unwrap();
        install(&dir, &store, true);
    }
}

#[test]
#[ignore = "requires PNPM_BIN and loopback registry"]
fn bundled_optional_remains_absent_when_runner_changes_override_applicability() {
    use super::generated_installs::with_registry;
    use locksmith::{
        MergeContext, MergeTarget, RegistryMetadata, RegistryRequest, WorkspaceConfig, merge,
    };
    use std::{collections::BTreeMap, env, process::Command};

    let root = tempfile::tempdir().unwrap();
    let consumer = json!({"name":"consumer","version":"1.2.0",
        "optionalDependencies":{"leaf":"1.2.0"},"bundledDependencies":["leaf"]});
    let leaf = json!({"name":"leaf","version":"1.2.0"});
    let rules = json!({"consumer@> =1.0.0>leaf":"-"});
    with_registry(vec![consumer.clone(), leaf], root.path(), |registry| {
        let dir = root.path().join("project");
        fs::create_dir(&dir).unwrap();
        let settings = json!({"packages":[],"overrides":rules,"minimumReleaseAge":0});
        let manifest = json!({"name":"fixture","private":true,"dependencies":{"consumer":"1.2.0","leaf":"1.2.0"},"pnpm":settings});
        fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
        fs::write(
            dir.join("pnpm-workspace.yaml"),
            serde_saphyr::to_string(&settings).unwrap(),
        )
        .unwrap();
        // This fixture examines registry-derived lock records. A lock-only
        // install avoids unpacking the synthetic registry's minimal tarballs.
        let result = Command::new(env::var_os("PNPM_BIN").unwrap())
            .current_dir(&dir)
            .env("CI", "true")
            .env("NO_PROXY", "127.0.0.1")
            .env("XDG_CACHE_HOME", root.path().join("cache"))
            .args([
                "install",
                "--lockfile-only",
                "--ignore-scripts",
                "--no-frozen-lockfile",
                "--config.manage-package-manager-versions=false",
            ])
            .arg(format!("--registry={registry}"))
            .arg("--store-dir")
            .arg(root.path().join("store"))
            .output()
            .unwrap();
        super::assert_success(result);
        let native =
            Lockfile::parse(&fs::read_to_string(dir.join("pnpm-lock.yaml")).unwrap()).unwrap();
        let native_doc = native.project().unwrap();
        assert!(
            native_doc["snapshots"]["consumer@1.2.0"]["optionalDependencies"]
                .get("leaf")
                .is_none()
        );
        let other_version = if super::pnpm_version().major() >= 12 {
            "10.34.9"
        } else {
            "12.21.0"
        };
        let source =
            WorkspaceConfig::from_pnpm_version(&settings, &other_version.parse().unwrap()).unwrap();
        let target = cfg(&settings);
        let mut source_doc = native_doc.clone();
        // Exercise a source without recorded bundling metadata. The published
        // manifest must settle the omission instead of synthesizing an edge.
        let package = source_doc["packages"]["consumer@1.2.0"]
            .as_object_mut()
            .unwrap();
        package.remove("bundledDependencies");
        package.remove("bundleDependencies");
        let original = Lockfile::parse(&source_doc.to_string()).unwrap();
        let mut metadata = RegistryMetadata::default();
        let mut published = consumer.clone();
        published["dist"] = json!({"integrity":native_doc["packages"]["consumer@1.2.0"]["resolution"]["integrity"],
            "tarball":format!("{registry}/consumer/-/consumer-1.2.0.tgz")});
        metadata
            .insert(
                &RegistryRequest::Manifest {
                    name: "consumer".into(),
                    version: "1.2.0".into(),
                },
                published,
                registry,
                false,
            )
            .unwrap();
        let run = |registry| {
            merge(
                &original,
                &original,
                &original,
                Some(&MergeContext {
                    target: MergeTarget::Ours,
                    manifests: &BTreeMap::from([(".".into(), manifest.clone())]),
                    configurations: [&source; 3],
                    configuration: &target,
                    patches: &BTreeMap::new(),
                    registry,
                }),
            )
        };
        let runner = super::pnpm_version();
        if (runner.major() == 11 && runner >= &node_semver::Version::from((11, 28, 6)))
            || runner >= &node_semver::Version::from((12, 22, 0))
        {
            // The strict grammar matches the unconditional parent-qualified
            // removal, and these runners also remove metadata-only peers.
            // Every possible authored role is therefore absent, independent
            // of the omitted bundling metadata; no registry evidence needed.
            let offline = run(None).unwrap();
            assert_eq!(
                offline.project().unwrap()["snapshots"],
                native_doc["snapshots"]
            );
        } else {
            assert!(
                matches!(run(None), Err(locksmith::LockfileError::ResolutionRequired {request:Some(request),..})
                if request.as_ref() == &RegistryRequest::Manifest{name:"consumer".into(),version:"1.2.0".into()})
            );
        }
        let out = run(Some(&metadata)).unwrap();
        assert_eq!(out.project().unwrap()["snapshots"], native_doc["snapshots"]);
    });
}

#[test]
#[ignore = "requires PNPM_BIN"]
fn competing_override_order_matches_local_pnpm_install() {
    use std::{collections::BTreeMap, process::Command};
    let root = tempfile::tempdir().unwrap();
    let orders = [
        ["1.x", "2.x", "1.x || 2.x"],
        ["1.x", "1.x || 2.x", "2.x"],
        ["2.x", "1.x", "1.x || 2.x"],
        ["2.x", "1.x || 2.x", "1.x"],
        ["1.x || 2.x", "1.x", "2.x"],
        ["1.x || 2.x", "2.x", "1.x"],
    ];
    let mut cases: Vec<_> = orders
        .into_iter()
        .map(|ranges| (">=1.0.0 <3.0.0", ranges.to_vec()))
        .collect();
    let runner = super::pnpm_version();
    if (runner.major() == 11 && runner >= &(11, 28, 13).into()) || runner >= &(12, 22, 0).into() {
        let large = ">=1.0.0-18446744073709551616 <1.0.0";
        let alpha = ">=1.0.0-0a <1.0.0";
        cases.extend([("*", vec![large, alpha]), ("*", vec![alpha, large])]);
    }
    for (case, (declaration, ranges)) in cases.into_iter().enumerate() {
        let dir = root.path().join(case.to_string());
        fs::create_dir_all(&dir).unwrap();
        let overrides = ranges
            .iter()
            .enumerate()
            .map(|(i, range)| (format!("leaf@{range}"), json!(format!("link:targets/{i}"))))
            .collect::<serde_json::Map<_, _>>();
        let config = json!({"packages":[],"overrides":overrides});
        let manifest = json!({"name":"consumer","private":true,"dependencies":{"leaf":declaration},"pnpm":{"overrides":overrides}});
        fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
        fs::write(
            dir.join("pnpm-workspace.yaml"),
            serde_saphyr::to_string(&config).unwrap(),
        )
        .unwrap();
        for i in 0..ranges.len() {
            let package = dir.join("targets").join(i.to_string());
            fs::create_dir_all(&package).unwrap();
            fs::write(
                package.join("package.json"),
                json!({"name":"leaf","version":format!("{}.0.0",i+1)}).to_string(),
            )
            .unwrap();
        }
        let result = Command::new(std::env::var_os("PNPM_BIN").unwrap())
            .current_dir(&dir)
            .env("CI", "true")
            .args([
                "install",
                "--lockfile-only",
                "--no-frozen-lockfile",
                "--ignore-scripts",
                "--offline",
                "--config.manage-package-manager-versions=false",
                "--store-dir",
            ])
            .arg(root.path().join("store"))
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let native =
            Lockfile::parse(&fs::read_to_string(dir.join("pnpm-lock.yaml")).unwrap()).unwrap();
        native
            .validate_workspace(
                &BTreeMap::from([(".".into(), manifest)]),
                &Default::default(),
                &cfg(&config),
                &BTreeMap::new(),
                locksmith::ValidateOptions::default(),
                |_| Ok(None),
            )
            .unwrap_or_else(|err| panic!("{ranges:?}: {err:?}"));
    }
}

#[test]
#[ignore = "requires PNPM_BIN and loopback registry"]
fn restored_optional_dependency_transitions_between_ordinary_and_peer_roles() {
    use super::generated_installs::{native_install, with_registry};
    use locksmith::{
        MergeContext, MergeTarget, RegistryMetadata, RegistryRequest, WorkspaceConfig, merge,
    };
    use std::collections::BTreeMap;
    for (selector, bundled, materialized) in [
        ("1.2.0", false, true),
        ("1.2.0", true, false),
        ("1.0.900719925474100", false, false),
    ] {
        for bound in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let mut consumer = json!({"name":"consumer","version":"1.0.0",
        "optionalDependencies":{"leaf":selector},
        "peerDependencies":{"leaf":"^0.5"},
        "peerDependenciesMeta":{"leaf":{"optional":true}}});
            if bundled {
                consumer["bundledDependencies"] = json!(["leaf"]);
            }
            let holder = json!({"name":"holder","version":"1.0.0","dependencies":{"leaf":"1.2.0"}});
            let leaf = json!({"name":"leaf","version":"1.2.0"});
            let peer = json!({"name":"leaf","version":"0.5.0"});
            with_registry(
                vec![consumer.clone(), holder, peer, leaf],
                root.path(),
                |registry| {
                    let dir = root.path().join("project");
                    fs::create_dir(&dir).unwrap();
                    let settings = json!({"packages":[],"overrides":{"consumer>leaf@> =1.0.0":"-"},"minimumReleaseAge":0});
                    let mut manifest = json!({"name":"fixture","private":true,"dependencies":{"consumer":"1.0.0","holder":"1.0.0"},"pnpm":settings});
                    if bound {
                        manifest["dependencies"]["leaf"] = "0.5.0".into();
                    }
                    fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
                    fs::write(
                        dir.join("pnpm-workspace.yaml"),
                        serde_saphyr::to_string(&settings).unwrap(),
                    )
                    .unwrap();
                    let native = native_install(&dir, &root.path().join("store"), registry, false);
                    let doc = native.project().unwrap();
                    let runner = super::pnpm_version();
                    let modern = runner.major() >= 12
                        && runner < &(12, 30, 0).into()
                        && (runner < &(12, 22, 0).into()
                            || selector.parse::<node_semver::Version>().is_err());
                    let bound_key = "consumer@1.0.0(leaf@0.5.0)";
                    let legacy_ref = if bound { "1.0.0(leaf@0.5.0)" } else { "1.0.0" };
                    let legacy_key = format!("consumer@{legacy_ref}");
                    let current_key = if modern {
                        "consumer@1.0.0"
                    } else {
                        legacy_key.as_str()
                    };
                    assert_eq!(
                        doc["packages"]["consumer@1.0.0"]["peerDependencies"]["leaf"].as_str(),
                        (!modern).then_some("^0.5")
                    );
                    assert_eq!(
                        doc["snapshots"][current_key]["optionalDependencies"]["leaf"].as_str(),
                        if modern {
                            materialized.then_some("1.2.0")
                        } else {
                            bound.then_some("0.5.0")
                        }
                    );
                    assert_eq!(doc["snapshots"].get(bound_key).is_some(), bound && !modern);
                    let mut other = doc.clone();
                    let package = other["packages"]["consumer@1.0.0"].as_object_mut().unwrap();
                    if modern {
                        package.insert("peerDependencies".into(), json!({"leaf":"^0.5"}));
                        package.insert(
                            "peerDependenciesMeta".into(),
                            json!({"leaf":{"optional":true}}),
                        );
                        other["importers"]["."]["dependencies"]["consumer"]["version"] =
                            legacy_ref.into();
                        other["snapshots"]
                            .as_object_mut()
                            .unwrap()
                            .remove("consumer@1.0.0");
                        other["snapshots"][&legacy_key] = if bound {
                            json!({"optionalDependencies":{"leaf":"0.5.0"}})
                        } else {
                            json!({})
                        };
                    } else {
                        package.remove("peerDependencies");
                        package.remove("peerDependenciesMeta");
                        other["importers"]["."]["dependencies"]["consumer"]["version"] =
                            "1.0.0".into();
                        other["snapshots"]
                            .as_object_mut()
                            .unwrap()
                            .remove(&legacy_key);
                        other["snapshots"]["consumer@1.0.0"] = if materialized {
                            json!({"optionalDependencies":{"leaf":"1.2.0"}})
                        } else {
                            json!({})
                        };
                    }
                    let source = Lockfile::parse(&other.to_string()).unwrap();
                    let other_runner = if modern { "9.15.9" } else { "12.21.0" };
                    let before = WorkspaceConfig::from_pnpm_version(
                        &settings,
                        &other_runner.parse().unwrap(),
                    )
                    .unwrap();
                    let after = cfg(&settings);
                    let manifests = BTreeMap::from([(".".into(), manifest)]);
                    let mut publications = RegistryMetadata::default();
                    let mut published = consumer.clone();
                    published["dist"] = json!({"integrity":doc["packages"]["consumer@1.0.0"]["resolution"]["integrity"],"tarball":format!("{registry}/consumer/-/consumer-1.0.0.tgz")});
                    publications
                        .insert(
                            &RegistryRequest::Manifest {
                                name: "consumer".into(),
                                version: "1.0.0".into(),
                            },
                            published,
                            registry,
                            false,
                        )
                        .unwrap();
                    let context = MergeContext {
                        target: MergeTarget::Ours,
                        manifests: &manifests,
                        configurations: [&before; 3],
                        configuration: &after,
                        patches: &BTreeMap::new(),
                        registry: Some(&publications),
                    };
                    let output = merge(&source, &source, &source, Some(&context)).unwrap();
                    for section in ["importers", "packages", "snapshots"] {
                        assert_eq!(
                            output.project().unwrap()[section],
                            doc[section],
                            "{section}, runner {}, bound={bound}",
                            super::pnpm_version()
                        );
                    }
                    fs::write(
                        dir.join("pnpm-lock.yaml"),
                        output.to_yaml(locksmith::FormatOptions::default()).unwrap(),
                    )
                    .unwrap();
                    let frozen = native_install(&dir, &root.path().join("store"), registry, true);
                    for section in ["importers", "packages", "snapshots"] {
                        assert_eq!(frozen.project().unwrap()[section], doc[section]);
                    }
                },
            );
        }
    }
}

#[test]
#[ignore = "requires PNPM_BIN and local HTTP registry"]
fn unresolved_optional_takes_native_precedence_over_promoted_alias() {
    native_optional_and_promoted_peer_roles(Some("1.0.900719925474100"), false, false);
}

#[test]
#[ignore = "requires PNPM_BIN and local HTTP registry"]
fn exposed_peer_alias_is_an_ordinary_dependency_after_runner_change() {
    native_optional_and_promoted_peer_roles(Some("1.2.0"), false, false);
}

#[test]
#[ignore = "requires PNPM_BIN and local HTTP registry"]
fn excluded_optional_alias_still_has_a_runner_specific_peer_role() {
    native_optional_and_promoted_peer_roles(Some("1.2.0"), true, false);
}

#[test]
#[ignore = "requires PNPM_BIN and local HTTP registry"]
fn peer_only_promoted_alias_records_native_fallback_metadata() {
    native_optional_and_promoted_peer_roles(None, false, false);
}

#[test]
#[ignore = "requires PNPM_BIN and local HTTP registry"]
fn peer_only_same_name_alias_uses_native_runner_role() {
    native_optional_and_promoted_peer_roles(None, false, true);
}

fn native_optional_and_promoted_peer_roles(
    selector: Option<&str>,
    ignored: bool,
    self_alias: bool,
) {
    use super::generated_installs::{native_install, with_registry};
    use locksmith::{
        MergeContext, MergeTarget, RegistryMetadata, RegistryRequest, WorkspaceConfig, merge,
    };
    use std::collections::BTreeMap;
    // pnpm 9 and 10 represent non-range peer overrides differently.
    // This witness models the two pinned runner policies. Earlier 11.x/12.x
    // releases have distinct fallback-metadata and promotion policies.
    if !["11.28.12", "12.21.0"]
        .iter()
        .any(|runner| super::pnpm_version() == &runner.parse::<node_semver::Version>().unwrap())
    {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let alias_reference = if self_alias {
        "1.2.0"
    } else {
        "replacement@0.5.0"
    };
    let mut consumer = json!({"name":"consumer","version":"1.0.0",
        "peerDependencies":{"leaf":"^0.5"}});
    if let Some(selector) = selector {
        consumer["optionalDependencies"] = json!({"leaf":selector});
    }
    let holder = json!({"name":"holder","version":"1.0.0","dependencies":{"leaf":"1.2.0"}});
    let leaf = json!({"name":"leaf","version":"1.2.0"});
    let replacement = json!({"name":"replacement","version":"0.5.0"});
    with_registry(
        vec![consumer.clone(), holder, leaf, replacement],
        root.path(),
        |registry| {
            let dir = root.path().join("project");
            fs::create_dir(&dir).unwrap();
            let mut settings = json!({"packages":[],"minimumReleaseAge":0,"autoInstallPeers":false,"ignoredOptionalDependencies":if ignored {vec!["leaf"]} else {vec![]},"overrides":{
                "consumer>leaf@> =1.0.0":"-","consumer>leaf@^0.5":"npm:replacement@0.5.0"
            }});
            if self_alias {
                settings["overrides"]["consumer>leaf@^0.5"] = json!("npm:leaf@1.2.0");
            }
            if selector.is_none() {
                settings["overrides"]
                    .as_object_mut()
                    .unwrap()
                    .remove("consumer>leaf@> =1.0.0");
            }
            let manifest = json!({"name":"fixture","private":true,
            "dependencies":{"consumer":"1.0.0","holder":"1.0.0","replacement":"0.5.0"},
            "pnpm":settings});
            fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
            fs::write(
                dir.join("pnpm-workspace.yaml"),
                serde_saphyr::to_string(&settings).unwrap(),
            )
            .unwrap();
            let native = native_install(&dir, &root.path().join("store"), registry, false);
            let doc = native.project().unwrap();
            let modern = super::pnpm_version().major() >= 12;
            let resolvable = selector == Some("1.2.0");
            let peer_only = selector.is_none();
            assert_eq!(
                doc["snapshots"]["consumer@1.0.0"]["dependencies"]["leaf"].as_str(),
                (!modern).then_some(alias_reference)
            );
            assert_eq!(
                doc["snapshots"]["consumer@1.0.0"]["optionalDependencies"]["leaf"].as_str(),
                (modern && resolvable && !ignored).then_some("1.2.0")
            );
            assert_eq!(
                doc["packages"]["consumer@1.0.0"]["peerDependencies"]["leaf"].as_str(),
                (!modern || ignored || peer_only).then_some("^0.5")
            );
            let mut before_doc = doc.clone();
            let before_runner = if peer_only {
                // The pre-11.28.7 npm runner promoted ordinary peer aliases
                // without retaining their declaration in package metadata.
                before_doc["packages"]["consumer@1.0.0"]
                    .as_object_mut()
                    .unwrap()
                    .remove("peerDependencies");
                before_doc["snapshots"]["consumer@1.0.0"] =
                    json!({"dependencies":{"leaf":alias_reference}});
                "11.28.6"
            } else if modern {
                before_doc["packages"]["consumer@1.0.0"]["peerDependencies"] =
                    json!({"leaf":"^0.5"});
                before_doc["snapshots"]["consumer@1.0.0"] =
                    json!({"dependencies":{"leaf":alias_reference}});
                "11.28.12"
            } else {
                if !ignored {
                    before_doc["packages"]["consumer@1.0.0"]
                        .as_object_mut()
                        .unwrap()
                        .remove("peerDependencies");
                }
                before_doc["snapshots"]["consumer@1.0.0"] = if resolvable && !ignored {
                    json!({"optionalDependencies":{"leaf":"1.2.0"}})
                } else {
                    json!({})
                };
                "12.21.0"
            };
            let before_lock = Lockfile::parse(&before_doc.to_string()).unwrap();
            let before =
                WorkspaceConfig::from_pnpm_version(&settings, &before_runner.parse().unwrap())
                    .unwrap();
            let after = cfg(&settings);
            let manifests = BTreeMap::from([(".".into(), manifest)]);
            let mut publications = RegistryMetadata::default();
            let mut published = consumer.clone();
            published["dist"] = json!({"integrity":doc["packages"]["consumer@1.0.0"]["resolution"]["integrity"],"tarball":format!("{registry}/consumer/-/consumer-1.0.0.tgz")});
            publications
                .insert(
                    &RegistryRequest::Manifest {
                        name: "consumer".into(),
                        version: "1.0.0".into(),
                    },
                    published.clone(),
                    registry,
                    false,
                )
                .unwrap();
            let mut fresh_registry = publications.clone();
            fresh_registry
                .insert(
                    &RegistryRequest::Version {
                        name: "consumer".into(),
                        selector: "1.0.0".into(),
                    },
                    published,
                    registry,
                    false,
                )
                .unwrap();
            let mut fresh_doc = doc.clone();
            fresh_doc["importers"]["."]["dependencies"]
                .as_object_mut()
                .unwrap()
                .remove("consumer");
            fresh_doc["packages"]
                .as_object_mut()
                .unwrap()
                .remove("consumer@1.0.0");
            fresh_doc["snapshots"]
                .as_object_mut()
                .unwrap()
                .remove("consumer@1.0.0");
            let fresh = Lockfile::parse(&fresh_doc.to_string()).unwrap();
            let expanded = merge(
                &fresh,
                &fresh,
                &fresh,
                Some(&MergeContext {
                    target: MergeTarget::Ours,
                    manifests: &manifests,
                    configurations: [&after; 3],
                    configuration: &after,
                    patches: &BTreeMap::new(),
                    registry: Some(&fresh_registry),
                }),
            )
            .unwrap();
            for section in ["importers", "packages", "snapshots"] {
                assert_eq!(
                    expanded.project().unwrap()[section],
                    doc[section],
                    "expansion {section}"
                );
            }
            let output = merge(
                &before_lock,
                &before_lock,
                &before_lock,
                Some(&MergeContext {
                    target: MergeTarget::Ours,
                    manifests: &manifests,
                    configurations: [&before; 3],
                    configuration: &after,
                    patches: &BTreeMap::new(),
                    registry: Some(&publications),
                }),
            )
            .unwrap();
            for section in ["importers", "packages", "snapshots"] {
                assert_eq!(
                    output.project().unwrap()[section],
                    doc[section],
                    "{section}, runner {}",
                    super::pnpm_version()
                );
            }
            fs::write(
                dir.join("pnpm-lock.yaml"),
                output.to_yaml(locksmith::FormatOptions::default()).unwrap(),
            )
            .unwrap();
            let frozen = native_install(&dir, &root.path().join("store"), registry, true);
            for section in ["importers", "packages", "snapshots"] {
                assert_eq!(frozen.project().unwrap()[section], doc[section]);
            }
        },
    );
}

#[test]
#[ignore = "requires PNPM_BIN and local HTTP registry"]
fn fixed_optional_override_omission_matches_native_without_publication() {
    use super::generated_installs::{native_install, with_registry};
    use locksmith::{MergeContext, MergeTarget, WorkspaceConfig, merge};
    use std::collections::BTreeMap;
    if super::pnpm_version().major() < 12 {
        return;
    }
    for (generic, expected) in [("1.0.900719925474100", None), ("3.0.0", Some("3.0.0"))] {
        let expected = if super::pnpm_version() >= &(12, 22, 0).into() {
            Some("2.0.0")
        } else {
            expected
        };
        let root = tempfile::tempdir().unwrap();
        let consumer =
            json!({"name":"consumer","version":"1.2.0","optionalDependencies":{"leaf":"1.0.0"}});
        let holder = json!({"name":"holder","version":"1.0.0","dependencies":{"other":"npm:leaf@3.0.0","prior":"npm:leaf@2.0.0"}});
        let leaf2 = json!({"name":"leaf","version":"2.0.0"});
        let leaf3 = json!({"name":"leaf","version":"3.0.0"});
        with_registry(
            vec![consumer, holder, leaf2, leaf3],
            root.path(),
            |registry| {
                let dir = root.path().join("project");
                fs::create_dir(&dir).unwrap();
                let settings = json!({"packages":[],"minimumReleaseAge":0,"overrides":{
                "consumer@> =1.0.0>leaf":"2.0.0","leaf":generic}});
                let manifest = json!({"name":"fixture","private":true,
                "dependencies":{"consumer":"1.2.0","holder":"1.0.0"},"pnpm":settings});
                fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
                fs::write(
                    dir.join("pnpm-workspace.yaml"),
                    serde_saphyr::to_string(&settings).unwrap(),
                )
                .unwrap();
                let native = native_install(&dir, &root.path().join("store"), registry, false);
                let doc = native.project().unwrap();
                assert_eq!(
                    doc["snapshots"]["consumer@1.2.0"]["optionalDependencies"]["leaf"].as_str(),
                    expected
                );
                let mut old_doc = doc.clone();
                old_doc["snapshots"]["consumer@1.2.0"] =
                    json!({"optionalDependencies":{"leaf":"2.0.0"}});
                let old_lock = Lockfile::parse(&old_doc.to_string()).unwrap();
                let before =
                    WorkspaceConfig::from_pnpm_version(&settings, &"11.28.12".parse().unwrap())
                        .unwrap();
                let after = cfg(&settings);
                let output = merge(
                    &old_lock,
                    &old_lock,
                    &old_lock,
                    Some(&MergeContext {
                        target: MergeTarget::Ours,
                        manifests: &BTreeMap::from([(".".into(), manifest)]),
                        configurations: [&before; 3],
                        configuration: &after,
                        patches: &BTreeMap::new(),
                        registry: None,
                    }),
                )
                .unwrap();
                for section in ["importers", "packages", "snapshots"] {
                    assert_eq!(
                        output.project().unwrap()[section],
                        doc[section],
                        "{generic}: {section}"
                    );
                }
            },
        );
    }
}

#[test]
#[ignore = "requires PNPM_BIN and loopback registry"]
fn unchanged_exact_optional_override_follows_the_runners_numeric_limit() {
    use super::generated_installs::{native_install, with_registry};
    use locksmith::{
        MergeContext, MergeTarget, RegistryMetadata, RegistryRequest, WorkspaceConfig, merge,
    };
    use std::collections::BTreeMap;
    if super::pnpm_version().major() != 11 && super::pnpm_version().major() != 12 {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let release = "1.0.900719925474100";
    let leaf_key = format!("leaf@{release}");
    let key = "consumer@1.0.0";
    let consumer =
        json!({"name":"consumer","version":"1.0.0","optionalDependencies":{"leaf":"1.2.0"}});
    let leaf = json!({"name":"leaf","version":release});
    with_registry(
        vec![consumer.clone(), leaf.clone()],
        root.path(),
        |registry| {
            let dir = root.path().join("project");
            fs::create_dir(&dir).unwrap();
            let settings = json!({"packages":[],"minimumReleaseAge":0,"autoInstallPeers":false,
            "overrides":{"consumer>leaf":release}});
            let manifest = json!({"name":"fixture","private":true,"dependencies":{"consumer":"1.0.0"},"pnpm":settings});
            fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
            fs::write(
                dir.join("pnpm-workspace.yaml"),
                serde_saphyr::to_string(&settings).unwrap(),
            )
            .unwrap();
            let native = native_install(&dir, &root.path().join("store"), registry, false);
            let doc = native.project().unwrap();
            let modern =
                super::pnpm_version().major() == 12 && super::pnpm_version() < &(12, 30, 0).into();
            assert_eq!(
                doc["snapshots"][key]["optionalDependencies"]["leaf"].as_str(),
                (!modern).then_some(release)
            );
            let before_runner = if modern { "11.28.12" } else { "12.21.0" };
            let before =
                WorkspaceConfig::from_pnpm_version(&settings, &before_runner.parse().unwrap())
                    .unwrap();
            let after = cfg(&settings);
            let manifests = BTreeMap::from([(".".into(), manifest)]);
            let mut publications = RegistryMetadata::default();
            let mut published = consumer.clone();
            published["dist"] = json!({"integrity":doc["packages"][key]["resolution"]["integrity"],
            "tarball":format!("{registry}/consumer/-/consumer-1.0.0.tgz")});
            publications
                .insert(
                    &RegistryRequest::Manifest {
                        name: "consumer".into(),
                        version: "1.0.0".into(),
                    },
                    published.clone(),
                    registry,
                    false,
                )
                .unwrap();
            let mut before_doc = doc.clone();
            if modern {
                // An exact native-omitted release is old npm evidence; native
                // repair removes it without retaining its unused package record.
                before_doc["snapshots"][key] = json!({"optionalDependencies":{"leaf":release}});
                before_doc["snapshots"][&leaf_key] = json!({});
                before_doc["packages"][&leaf_key] = json!({});
            } else {
                before_doc["snapshots"][key] = json!({});
                // Keep the large release as independent locked evidence, without
                // the source consumer using it.
            }
            let source = Lockfile::parse(&before_doc.to_string()).unwrap();
            let run =
                |source: &Lockfile, config: &WorkspaceConfig, publications: &RegistryMetadata| {
                    merge(
                        source,
                        source,
                        source,
                        Some(&MergeContext {
                            target: MergeTarget::Ours,
                            manifests: &manifests,
                            configurations: [config; 3],
                            configuration: &after,
                            patches: &BTreeMap::new(),
                            registry: Some(publications),
                        }),
                    )
                };
            let result = run(&source, &before, &publications).unwrap();
            for field in ["importers", "packages", "snapshots"] {
                assert_eq!(result.project().unwrap()[field], doc[field], "{field}");
            }
            if !modern {
                // No locked candidate: registry selection must identify exactly
                // the extended version and produce the same native snapshot.
                let mut leaf = leaf.clone();
                leaf["dist"] = json!({"integrity":doc["packages"][&leaf_key]["resolution"]["integrity"],
                "tarball":format!("{registry}/leaf/-/leaf-{release}.tgz")});
                publications
                    .insert(
                        &RegistryRequest::Version {
                            name: "leaf".into(),
                            selector: release.into(),
                        },
                        leaf,
                        registry,
                        false,
                    )
                    .unwrap();
                for field in ["packages", "snapshots"] {
                    before_doc[field].as_object_mut().unwrap().remove(&leaf_key);
                }
                let source = Lockfile::parse(&before_doc.to_string()).unwrap();
                let result = run(&source, &before, &publications).unwrap();
                for field in ["importers", "packages", "snapshots"] {
                    assert_eq!(
                        result.project().unwrap()[field],
                        doc[field],
                        "{field} publication"
                    );
                }
            }
        },
    );
}

#[test]
#[ignore = "requires PNPM_BIN and loopback registry"]
fn metadata_only_peer_overrides_follow_native_runner() {
    use super::generated_installs::{native_install, with_registry};
    use locksmith::{MergeContext, MergeTarget, RegistryMetadata, RegistryRequest, merge};
    use std::collections::BTreeMap;
    let root = tempfile::tempdir().unwrap();
    let consumer = json!({"name":"consumer","version":"1.0.0","peerDependenciesMeta":{"leaf":{"optional":true}}});
    let leaf = json!({"name":"leaf","version":"1.0.0"});
    with_registry(vec![consumer.clone(), leaf], root.path(), |registry| {
        for (i, rules) in [
            json!({"consumer>leaf":"-"}),
            json!({"consumer>leaf@^1":"-"}),
            json!({"consumer>leaf":"^2"}),
        ]
        .into_iter()
        .enumerate()
        {
            let dir = root.path().join(i.to_string());
            fs::create_dir(&dir).unwrap();
            let settings = json!({"packages":[],"minimumReleaseAge":0,"autoInstallPeers":false,"overrides":rules});
            let manifest = json!({"name":"fixture","private":true,"dependencies":{"consumer":"1.0.0","leaf":"1.0.0"},"pnpm":{"overrides":rules}});
            fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
            fs::write(
                dir.join("pnpm-workspace.yaml"),
                serde_saphyr::to_string(&settings).unwrap(),
            )
            .unwrap();
            fs::write(dir.join(".npmrc"), "auto-install-peers=false\n").unwrap();
            let native = native_install(
                &dir,
                &root.path().join(format!("store-{i}")),
                registry,
                false,
            );
            let doc = native.project().unwrap();
            let runner = super::pnpm_version();
            let removable = match runner.major() {
                11 => runner >= &node_semver::Version::from((11, 28, 6)),
                12 => runner >= &node_semver::Version::from((12, 11, 0)),
                major => major > 12,
            };
            let removed = removable && i < 2;
            let key = "consumer@1.0.0";
            assert_eq!(
                doc["packages"][key]["peerDependencies"]["leaf"].as_str(),
                (!removed).then_some("*")
            );
            let bound = "consumer@1.0.0(leaf@1.0.0)";
            assert_eq!(doc["snapshots"].get(bound).is_some(), !removed);
            let mut fresh = doc.clone();
            fresh["importers"]["."]["dependencies"]
                .as_object_mut()
                .unwrap()
                .remove("consumer");
            fresh["packages"].as_object_mut().unwrap().remove(key);
            fresh["snapshots"]
                .as_object_mut()
                .unwrap()
                .remove(if removed { key } else { bound });
            let fresh = Lockfile::parse(&fresh.to_string()).unwrap();
            let mut raw = consumer.clone();
            raw["dist"] = json!({"integrity":doc["packages"][key]["resolution"]["integrity"],
                "tarball":format!("{registry}/consumer/-/consumer-1.0.0.tgz")});
            let mut publications = RegistryMetadata::default();
            publications
                .insert(
                    &RegistryRequest::Version {
                        name: "consumer".into(),
                        selector: "1.0.0".into(),
                    },
                    raw,
                    registry,
                    false,
                )
                .unwrap();
            let config = cfg(&settings);
            let output = merge(
                &fresh,
                &fresh,
                &fresh,
                Some(&MergeContext {
                    target: MergeTarget::Ours,
                    manifests: &BTreeMap::from([(".".into(), manifest)]),
                    configurations: [&config; 3],
                    configuration: &config,
                    patches: &BTreeMap::new(),
                    registry: Some(&publications),
                }),
            )
            .unwrap();
            for field in ["importers", "packages", "snapshots"] {
                assert_eq!(
                    output.project().unwrap()[field],
                    doc[field],
                    "{runner}, {rules} {field}"
                );
            }
        }
    });
}

#[test]
#[ignore = "requires PNPM_BIN and loopback registry"]
fn unchanged_promoted_alias_preserves_native_npm_snapshot_across_removal_policy_boundary() {
    use super::generated_installs::{native_install, with_registry};
    use locksmith::{
        MergeContext, MergeTarget, RegistryMetadata, RegistryRequest, WorkspaceConfig, merge,
    };
    use std::collections::BTreeMap;
    // The fixture uses the exact pinned npm runner's installation and
    // compares the documented 11.28.6 policy boundary (before retention
    // of fallback metadata began in 11.28.7).
    if super::pnpm_version() != &"10.34.9".parse::<node_semver::Version>().unwrap() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let consumer = json!({"name":"consumer","version":"1.0.0","optionalDependencies":{"leaf":"1.2.0"},
        "peerDependencies":{"leaf":"^0.5"}});
    let leaf = json!({"name":"leaf","version":"1.2.0"});
    let replacement = json!({"name":"replacement","version":"0.5.0"});
    with_registry(
        vec![consumer.clone(), leaf, replacement],
        root.path(),
        |registry| {
            let dir = root.path().join("project");
            fs::create_dir(&dir).unwrap();
            let settings = json!({"packages":[],"minimumReleaseAge":0,"autoInstallPeers":false,
            "overrides":{"consumer>leaf@1.2.0":"-","consumer>leaf@^0.5":"npm:replacement@0.5.0"}});
            let manifest = json!({"name":"fixture","private":true,"dependencies":{"consumer":"1.0.0","replacement":"0.5.0"},"pnpm":settings});
            fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
            fs::write(
                dir.join("pnpm-workspace.yaml"),
                serde_saphyr::to_string(&settings).unwrap(),
            )
            .unwrap();
            let native = native_install(&dir, &root.path().join("store"), registry, false);
            let doc = native.project().unwrap();
            let key = "consumer@1.0.0";
            assert_eq!(
                doc["snapshots"][key],
                json!({"dependencies":{"leaf":"replacement@0.5.0"}})
            );
            assert!(doc["packages"][key].get("peerDependencies").is_none());
            let source = cfg(&settings);
            let target =
                WorkspaceConfig::from_pnpm_version(&settings, &"11.28.6".parse().unwrap()).unwrap();
            let mut published = consumer.clone();
            published["dist"] = json!({"integrity":doc["packages"][key]["resolution"]["integrity"],
            "tarball":format!("{registry}/consumer/-/consumer-1.0.0.tgz")});
            let mut publications = RegistryMetadata::default();
            publications
                .insert(
                    &RegistryRequest::Manifest {
                        name: "consumer".into(),
                        version: "1.0.0".into(),
                    },
                    published,
                    registry,
                    false,
                )
                .unwrap();
            let output = merge(
                &native,
                &native,
                &native,
                Some(&MergeContext {
                    target: MergeTarget::Ours,
                    manifests: &BTreeMap::from([(".".into(), manifest)]),
                    configurations: [&source; 3],
                    configuration: &target,
                    patches: &BTreeMap::new(),
                    registry: Some(&publications),
                }),
            )
            .unwrap();
            for field in ["importers", "packages", "snapshots"] {
                assert_eq!(output.project().unwrap()[field], doc[field], "{field}");
            }
        },
    );
}

#[test]
#[ignore = "requires PNPM_BIN and loopback registry"]
fn peer_override_range_classification_uses_runner_grammar() {
    use super::generated_installs::{native_install, with_registry};
    use locksmith::{
        ConvergeOptions, MergeContext, MergeTarget, RepairContext, converge, merge, repair,
    };
    use std::collections::BTreeMap;
    let runner = super::pnpm_version();
    // pnpm 9 predates this peer-range classification in its override hook.
    if !matches!(runner.major(), 10 | 11) {
        return;
    }
    let version = "1.0.900719925474100";
    let root = tempfile::tempdir().unwrap();
    let consumer = json!({"name":"consumer","version":"1.0.0","peerDependencies":{"leaf":"^1"}});
    let leaf = json!({"name":"leaf","version":version});
    with_registry(vec![consumer, leaf], root.path(), |registry| {
        let dir = root.path().join("workspace");
        fs::create_dir(&dir).unwrap();
        let rules = json!({"consumer>leaf":version});
        let settings = json!({"packages":[],"autoInstallPeers":false,"overrides":rules});
        let manifest = json!({"name":"fixture","private":true,"pnpm":{"overrides":rules},"dependencies":{"consumer":"1.0.0","leaf":version}});
        fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
        fs::write(
            dir.join("pnpm-workspace.yaml"),
            serde_saphyr::to_string(&settings).unwrap(),
        )
        .unwrap();
        fs::write(dir.join(".npmrc"), "auto-install-peers=false\n").unwrap();
        let lock = native_install(&dir, &root.path().join("store"), registry, false);
        let doc = lock.project().unwrap();
        assert_eq!(
            doc["packages"]["consumer@1.0.0"]["peerDependencies"]["leaf"],
            version
        );
        let key = format!("consumer@1.0.0(leaf@{version})");
        assert_eq!(doc["snapshots"][key]["dependencies"]["leaf"], version);
        let configuration = cfg(&settings);
        let manifests = BTreeMap::from([(".".into(), manifest)]);
        let patches = BTreeMap::new();
        lock.validate_workspace(
            &manifests,
            &Default::default(),
            &configuration,
            &patches,
            Default::default(),
            |_| Ok(None),
        )
        .unwrap();
        let repaired = repair(
            &lock.to_yaml(Default::default()).unwrap(),
            &RepairContext {
                manifests: &manifests,
                configuration: &configuration,
                patches: &patches,
                parents: &[],
                registry: None,
                no_orphans: false,
            },
        )
        .unwrap();
        let converged = converge(
            &lock,
            &lock,
            &[],
            ConvergeOptions {
                configuration: Some(&configuration),
                ..Default::default()
            },
        )
        .unwrap();
        let merged = merge(
            &lock,
            &lock,
            &lock,
            Some(&MergeContext {
                target: MergeTarget::Ours,
                manifests: &manifests,
                configurations: [&configuration; 3],
                configuration: &configuration,
                patches: &patches,
                registry: None,
            }),
        )
        .unwrap();
        for result in [repaired, converged, merged] {
            for section in ["importers", "packages", "snapshots"] {
                assert_eq!(
                    result.project().unwrap()[section],
                    doc[section],
                    "{section}"
                );
            }
        }
    });
}

#[test]
#[ignore = "requires PNPM_BIN and loopback registry"]
fn dependency_group_override_matches_native_install() {
    use super::generated_installs::{native_install, with_registry};
    use std::collections::BTreeMap;
    if super::pnpm_version() < &"12.17.0".parse().unwrap() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    with_registry(
        vec![json!({"name":"leaf","version":"1.0.0"})],
        root.path(),
        |registry| {
            for field in [
                "dependencies",
                "optionalDependencies",
                "peerDependencies",
                "devDependencies",
            ] {
                for (suffix, matching) in [
                    ("prod", "dependencies"),
                    ("optional", "optionalDependencies"),
                    ("peer", "peerDependencies"),
                ] {
                    let dir = root.path().join(format!("{field}-{suffix}"));
                    fs::create_dir(&dir).unwrap();
                    let settings = json!({"packages":[],"registry":registry,"minimumReleaseAge":0,
                    "overrides":{(format!("leaf:{suffix}")):"-"}});
                    let manifest = json!({"name":"consumer","version":"1.0.0","private":true,
                    (field):{"leaf":"1.0.0"}});
                    fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
                    fs::write(
                        dir.join("pnpm-workspace.yaml"),
                        serde_saphyr::to_string(&settings).unwrap(),
                    )
                    .unwrap();
                    let lock = native_install(&dir, &root.path().join("store"), registry, false);
                    let effective_group = if field == "peerDependencies" {
                        "dependencies"
                    } else {
                        field
                    };
                    assert_eq!(
                        lock.project().unwrap()["importers"]["."][effective_group]
                            .get("leaf")
                            .is_none(),
                        field == matching
                    );
                    lock.validate_workspace(
                        &BTreeMap::from([(".".into(), manifest)]),
                        &Default::default(),
                        &cfg(&settings),
                        &BTreeMap::new(),
                        Default::default(),
                        |_| Ok(None),
                    )
                    .unwrap();
                }
            }
        },
    );
}

#[test]
#[ignore = "requires PNPM_BIN and loopback registry"]
fn changing_group_overrides_matches_native_publication_and_extension_roles() {
    use super::generated_installs::{native_install, with_registry};
    use locksmith::{
        ConvergeOptions, MergeContext, MergeTarget, RegistryMetadata, RegistryRequest, converge,
        merge,
    };
    use std::collections::BTreeMap;
    if super::pnpm_version() < &"12.17.0".parse().unwrap() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let cases = [
        ("prod", "dependencies", false),
        ("optional", "optionalDependencies", false),
        ("peer", "peerDependencies", false),
        ("prod", "dependencies", true),
        ("optional", "optionalDependencies", true),
        ("optional", "optionalDependencies", false),
    ];
    let mut releases = vec![json!({"name":"leaf","version":"1.0.0"})];
    for (i, (_, field, extension)) in cases.iter().enumerate() {
        let mut consumer = json!({"name":format!("consumer-{i}"),"version":"1.0.0"});
        if !extension {
            consumer[*field] = json!({"leaf":"^1"});
        }
        if i == 5 {
            consumer["peerDependencies"] = json!({"leaf":"^1"});
            consumer["peerDependenciesMeta"] = json!({"leaf":{"optional":true}});
        }
        releases.push(consumer);
    }
    with_registry(releases.clone(), root.path(), |registry| {
        for (i, (suffix, field, extension)) in cases.into_iter().enumerate() {
            let name = format!("consumer-{i}");
            let key = format!("{name}@1.0.0");
            let manifest = json!({"name":"fixture","private":true,"dependencies":{(&name):"1.0.0","leaf":"1.0.0"}});
            let dir = root.path().join(&name);
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
            let mut before = json!({"packages":[],"minimumReleaseAge":0,"autoInstallPeers":false,"overrides":{(format!("{name}>leaf")):"^1"}});
            if extension {
                before["packageExtensions"] = json!({(&name):{(field):{"leaf":"^1"}}});
            }
            let mut after = before.clone();
            after["overrides"] = json!({(format!("{name}>leaf:{suffix}")):"-"});
            let install = |settings: &Value| {
                fs::write(
                    dir.join("pnpm-workspace.yaml"),
                    serde_saphyr::to_string(settings).unwrap(),
                )
                .unwrap();
                native_install(&dir, &root.path().join("store"), registry, false)
            };
            let old = install(&before);
            let native = install(&after);
            let native_doc = native.project().unwrap();
            assert_ne!(
                old.project().unwrap()["snapshots"],
                native_doc["snapshots"],
                "{name}"
            );
            let old_config = cfg(&before);
            let final_config = cfg(&after);
            let manifests = BTreeMap::from([(".".into(), manifest)]);
            let mut publications = RegistryMetadata::default();
            let mut published = releases[i + 1].clone();
            published["dist"] = json!({"integrity":native_doc["packages"][&key]["resolution"]["integrity"],
                "tarball":format!("{registry}/{name}/-/{name}-1.0.0.tgz")});
            publications
                .insert(
                    &RegistryRequest::Manifest {
                        name: name.clone(),
                        version: "1.0.0".into(),
                    },
                    published,
                    registry,
                    false,
                )
                .unwrap();
            let resolved = merge(
                &old,
                &old,
                &old,
                Some(&MergeContext {
                    target: MergeTarget::Ours,
                    manifests: &manifests,
                    configurations: [&old_config; 3],
                    configuration: &final_config,
                    patches: &BTreeMap::new(),
                    registry: Some(&publications),
                }),
            )
            .unwrap_or_else(|e| panic!("{name} merge: {e}"));
            let converged = converge(
                &old,
                &native,
                &[],
                ConvergeOptions {
                    configuration: Some(&final_config),
                    baseline_configuration: Some(&old_config),
                    registry: Some(&publications),
                    ..Default::default()
                },
            )
            .unwrap_or_else(|e| panic!("{name} converge: {e}"));
            for result in [resolved, converged] {
                for section in ["importers", "packages", "snapshots"] {
                    assert_eq!(
                        result.project().unwrap()[section],
                        native_doc[section],
                        "{name}: {section}"
                    );
                }
            }
            if suffix == "prod" && !extension {
                let restored = merge(
                    &native,
                    &native,
                    &native,
                    Some(&MergeContext {
                        target: MergeTarget::Ours,
                        manifests: &manifests,
                        configurations: [&final_config; 3],
                        configuration: &old_config,
                        patches: &BTreeMap::new(),
                        registry: Some(&publications),
                    }),
                )
                .unwrap_or_else(|e| panic!("{name} reverse merge: {e}"));
                for section in ["importers", "packages", "snapshots"] {
                    assert_eq!(
                        restored.project().unwrap()[section],
                        old.project().unwrap()[section],
                        "{name}: reverse {section}"
                    );
                }
            }
        }
    });
}

#[test]
#[ignore = "requires PNPM_BIN and loopback registry"]
fn optional_removal_does_not_revive_duplicate_production_declarations() {
    use super::generated_installs::{native_install, with_registry};
    use std::collections::BTreeMap;
    if super::pnpm_version() < &"12.17.0".parse().unwrap() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    with_registry(
        vec![json!({"name":"leaf","version":"1.0.0"})],
        root.path(),
        |registry| {
            for (i, additional) in [None, Some("devDependencies"), Some("peerDependencies")]
                .into_iter()
                .enumerate()
            {
                let dir = root.path().join(format!("duplicate-{i}"));
                fs::create_dir(&dir).unwrap();
                let settings = json!({"packages":[],"registry":registry,"minimumReleaseAge":0,
                    "overrides":{"leaf:optional":"-"}});
                let mut manifest = json!({"name":"consumer","version":"1.0.0","private":true,
                    "dependencies":{"leaf":"1.0.0"},"optionalDependencies":{"leaf":"1.0.0"}});
                if let Some(field) = additional {
                    manifest[field] = json!({"leaf":"1.0.0"});
                }
                fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
                fs::write(
                    dir.join("pnpm-workspace.yaml"),
                    serde_saphyr::to_string(&settings).unwrap(),
                )
                .unwrap();
                let lock = native_install(&dir, &root.path().join("store"), registry, false);
                let importer = &lock.project().unwrap()["importers"]["."];
                assert!(importer["optionalDependencies"].get("leaf").is_none());
                if additional.is_none() {
                    assert!(importer["dependencies"].get("leaf").is_none());
                }
                lock.validate_workspace(
                    &BTreeMap::from([(".".into(), manifest)]),
                    &Default::default(),
                    &cfg(&settings),
                    &BTreeMap::new(),
                    Default::default(),
                    |_| Ok(None),
                )
                .unwrap_or_else(|e| panic!("{additional:?}: {e}; {:?}", lock.project()));
            }
        },
    );
}

#[test]
#[ignore = "requires PNPM_BIN and loopback registry"]
fn changed_bound_peer_roles_agree_with_native_publication_projection() {
    use super::generated_installs::{native_install, with_registry};
    use locksmith::{ConvergeOptions, ManifestChange, RegistryMetadata, RegistryRequest, converge};
    if super::pnpm_version() < &"12.17.0".parse().unwrap() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let host = json!({"name":"host","version":"1.0.0","dependencies":{"leaf":"^1"},
        "peerDependencies":{"leaf":"^1"},"peerDependenciesMeta":{"leaf":{"optional":true}}});
    let mut required_host = host.clone();
    required_host["name"] = "required-host".into();
    required_host
        .as_object_mut()
        .unwrap()
        .remove("peerDependenciesMeta");
    with_registry(
        vec![
            host.clone(),
            required_host.clone(),
            json!({"name":"leaf","version":"1.0.0"}),
            json!({"name":"leaf","version":"2.0.0"}),
        ],
        root.path(),
        |registry| {
            for (host, name) in [(&host, "host"), (&required_host, "required-host")] {
                for (remove_prod, bound) in
                    [(false, false), (false, true), (true, true), (true, false)]
                {
                    let dir = root.path().join(format!("{name}-{remove_prod}-{bound}"));
                    fs::create_dir(&dir).unwrap();
                    let make = |range: &str, version: &str| {
                        let mut settings = json!({"packages":[],"minimumReleaseAge":0,"autoInstallPeers":false,
                        "overrides":{(format!("{name}>leaf:peer")):range}});
                        if remove_prod {
                            settings["overrides"][format!("{name}>leaf:prod")] = "-".into();
                        }
                        let mut manifest = json!({"name":"fixture","private":true,"dependencies":{(name):"1.0.0"}});
                        if bound {
                            manifest["dependencies"]["leaf"] = version.into();
                        }
                        fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
                        fs::write(
                            dir.join("pnpm-workspace.yaml"),
                            serde_saphyr::to_string(&settings).unwrap(),
                        )
                        .unwrap();
                        let native =
                            native_install(&dir, &root.path().join("store"), registry, false);
                        (settings, manifest, native)
                    };
                    let (before, old_manifest, old) = make("^1", "1.0.0");
                    let (after, new_manifest, native) = make("^2", "2.0.0");
                    let mut publication = (*host).clone();
                    publication["dist"] = json!({"integrity":native.project().unwrap()["packages"][format!("{name}@1.0.0")]["resolution"]["integrity"],
                    "tarball":format!("{registry}/{name}/-/{name}-1.0.0.tgz")});
                    let mut evidence = RegistryMetadata::default();
                    evidence
                        .insert(
                            &RegistryRequest::Manifest {
                                name: name.into(),
                                version: "1.0.0".into(),
                            },
                            publication,
                            registry,
                            false,
                        )
                        .unwrap();
                    let old_config = cfg(&before);
                    let final_config = cfg(&after);
                    let changes = [ManifestChange {
                        importer: ".",
                        before: Some(&old_manifest),
                        after: Some(&new_manifest),
                    }];
                    let result = converge(
                        &old,
                        &native,
                        &changes,
                        ConvergeOptions {
                            baseline_configuration: Some(&old_config),
                            configuration: Some(&final_config),
                            registry: Some(&evidence),
                            ..Default::default()
                        },
                    )
                    .unwrap_or_else(|e| panic!("{name}/{remove_prod}/{bound}: {e}"));
                    for section in ["importers", "packages", "snapshots"] {
                        assert_eq!(
                            result.project().unwrap()[section],
                            native.project().unwrap()[section],
                            "{name}/{remove_prod}/{bound} {section}"
                        );
                    }
                    if remove_prod && bound && name == "required-host" {
                        let expected = native.project().unwrap();
                        let mut missing_edge = expected.clone();
                        let instance = format!("{name}@1.0.0(leaf@2.0.0)");
                        let snapshot = &mut missing_edge["snapshots"][instance.as_str()];
                        let removed =
                            ["dependencies", "optionalDependencies"]
                                .into_iter()
                                .any(|group| {
                                    snapshot[group]
                                        .as_object_mut()
                                        .and_then(|edges| edges.remove("leaf"))
                                        .is_some()
                                });
                        assert!(removed, "expected the bound edge in {instance}: {snapshot}");
                        let missing_edge =
                            Lockfile::parse(&serde_saphyr::to_string(&missing_edge).unwrap())
                                .unwrap();
                        let corrected = converge(
                            &old,
                            &missing_edge,
                            &changes,
                            ConvergeOptions {
                                baseline_configuration: Some(&old_config),
                                configuration: Some(&final_config),
                                registry: Some(&evidence),
                                ..Default::default()
                            },
                        );
                        match corrected {
                            Ok(output) => assert_eq!(
                                output.project().unwrap()["snapshots"],
                                expected["snapshots"]
                            ),
                            Err(locksmith::LockfileError::ResolutionRequired {
                                path,
                                message,
                                request: None,
                            }) => {
                                assert_eq!(path, ["snapshots", &instance, "leaf"]);
                                assert_eq!(message, "recorded peer binding has no snapshot edge");
                            }
                            Err(error) => panic!("unexpected rejection of {instance}: {error}"),
                        }
                    }
                }
            }
        },
    );
}
#[test]
#[ignore = "requires PNPM_BIN"]
fn parentless_group_change_preserves_native_patched_instance_edges() {
    use super::generated_installs::{native_install, with_registry};
    use locksmith::{ConvergeOptions, RegistryMetadata, RegistryRequest, converge};
    use std::collections::BTreeMap;
    if super::pnpm_version() < &(12, 17, 0).into() {
        return;
    }
    for materialized in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let patch = "diff --git a/locksmith-marker.txt b/locksmith-marker.txt\nnew file mode 100644\nindex 0000000..e69de29\n--- /dev/null\n+++ b/locksmith-marker.txt\n@@ -0,0 +1 @@\n+patched\n";
        let patches = BTreeMap::from([("host.patch".into(), patch.to_owned())]);
        let host = json!({"name":"host","version":"1.0.0","optionalDependencies":{"leaf":"1.0.0"}});
        let leaf = json!({"name":"leaf","version":"2.0.0"});
        let mut releases = vec![host, leaf];
        if materialized {
            releases.push(json!({"name":"leaf","version":"1.0.0"}));
        }
        with_registry(releases, root.path(), |registry| {
            let store = root.path().join("store");
            let prepare = |id: &str, rule: bool| {
                let dir = root.path().join(id);
                fs::create_dir(&dir).unwrap();
                let mut settings = json!({"packages":[],"minimumReleaseAge":0,"patchedDependencies":{"host@1.0.0":"host.patch"}});
                if rule {
                    settings["overrides"] = json!({"leaf:optional":"2.0.0"});
                }
                let manifest = json!({"name":"fixture","private":true,"dependencies":{"host":"1.0.0"},"pnpm":settings});
                fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
                fs::write(
                    dir.join("pnpm-workspace.yaml"),
                    serde_saphyr::to_string(&settings).unwrap(),
                )
                .unwrap();
                fs::write(dir.join("host.patch"), patch).unwrap();
                let lock = native_install(&dir, &store, registry, false);
                (dir, cfg(&settings), lock)
            };
            let before = prepare("before", false);
            let after = prepare("after", true);
            let optional_pin = |lock: &Lockfile| {
                lock.project().unwrap()["snapshots"]
                    .as_object()
                    .unwrap()
                    .iter()
                    .find(|(key, _)| key.starts_with("host@1.0.0("))
                    .and_then(|(_, body)| body["optionalDependencies"]["leaf"].as_str())
                    .map(str::to_owned)
            };
            assert_eq!(
                optional_pin(&before.2),
                materialized.then(|| "1.0.0".to_owned())
            );
            assert_eq!(optional_pin(&after.2), Some("2.0.0".to_owned()));
            let mut evidence = RegistryMetadata::default();
            let host_pkg = &before.2.project().unwrap()["packages"]["host@1.0.0"];
            evidence.insert(&RegistryRequest::Manifest{name:"host".into(),version:"1.0.0".into()},
            json!({"name":"host","version":"1.0.0","optionalDependencies":{"leaf":"1.0.0"},"dist":{"integrity":host_pkg["resolution"]["integrity"],"tarball":format!("{registry}/host/-/host-1.0.0.tgz")}}), &format!("{registry}/"),false).unwrap();
            if let Some(pkg) = after.2.project().unwrap()["packages"].get("leaf@2.0.0") {
                evidence.insert(&RegistryRequest::Manifest{name:"leaf".into(),version:"2.0.0".into()},
                json!({"name":"leaf","version":"2.0.0","dist":{"integrity":pkg["resolution"]["integrity"],"tarball":format!("{registry}/leaf/-/leaf-2.0.0.tgz")}}), &format!("{registry}/"),false).unwrap();
            }
            if let Some(pkg) = before.2.project().unwrap()["packages"].get("leaf@1.0.0") {
                evidence.insert(&RegistryRequest::Manifest{name:"leaf".into(),version:"1.0.0".into()},json!({"name":"leaf","version":"1.0.0","dist":{"integrity":pkg["resolution"]["integrity"],"tarball":format!("{registry}/leaf/-/leaf-1.0.0.tgz")}}),registry,false).unwrap();
            }
            for (base, installed) in [(&before, &after), (&after, &before)] {
                let result = converge(
                    &base.2,
                    &installed.2,
                    &[],
                    ConvergeOptions {
                        baseline_configuration: Some(&base.1),
                        configuration: Some(&installed.1),
                        patches: Some(&patches),
                        registry: Some(&evidence),
                        ..Default::default()
                    },
                )
                .unwrap();
                assert_eq!(result.project(), installed.2.project());
                fs::write(
                    installed.0.join("pnpm-lock.yaml"),
                    result.to_yaml(locksmith::FormatOptions::default()).unwrap(),
                )
                .unwrap();
                assert_eq!(
                    native_install(&installed.0, &store, registry, true).project(),
                    result.project()
                );
            }
        });
    }
}

#[test]
#[ignore = "requires PNPM_BIN"]
fn native_registry_range_is_distinct_from_strict_workspace_range() {
    use super::generated_installs::{native_install, with_registry};
    use locksmith::{ConvergeOptions, converge};
    if super::pnpm_version() < &(12, 22, 0).into() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let raw = json!({"packages":[],"minimumReleaseAge":0});
    with_registry(
        vec![
            json!({"name":"leaf","version":"1.2.0"}),
            json!({"name":"leaf","version":"2.0.0"}),
        ],
        root.path(),
        |registry| {
            let prepare = |name: &str, selector: &str| {
                let dir = root.path().join(name);
                fs::create_dir(&dir).unwrap();
                let manifest = json!({"name":"fixture","private":true,"dependencies":{"leaf":selector},"pnpm":raw});
                fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
                fs::write(dir.join("pnpm-workspace.yaml"), raw.to_string()).unwrap();
                (
                    manifest,
                    native_install(&dir, &root.path().join("store"), registry, false),
                )
            };
            let (before, base) = prepare("before", "1.2.0");
            let (after, donor) = prepare("after", "^1 trailing");
            assert_eq!(
                donor.project().unwrap()["importers"]["."]["dependencies"]["leaf"]["version"],
                "1.2.0"
            );
            let config = cfg(&raw);
            let edits = [locksmith::ManifestChange {
                importer: ".",
                before: Some(&before),
                after: Some(&after),
            }];
            let result = converge(
                &base,
                &donor,
                &edits,
                ConvergeOptions {
                    baseline_configuration: Some(&config),
                    configuration: Some(&config),
                    ..Default::default()
                },
            )
            .unwrap();
            assert_eq!(result.project(), donor.project());
        },
    );
}

#[test]
#[ignore = "requires PNPM_BIN and loopback registry"]
fn group_specificity_and_normalized_selectors_match_native_install() {
    use super::generated_installs::{native_install, with_registry};
    use std::collections::BTreeMap;
    if super::pnpm_version() < &(12, 17, 0).into() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    with_registry(
        vec![
            json!({"name":"leaf","version":"1.0.0"}),
            json!({"name":"leaf","version":"2.0.0"}),
            json!({"name":"leaf","version":"3.0.0"}),
        ],
        root.path(),
        |registry| {
            for (i, overrides) in [
                json!({"leaf":"2.0.0","leaf:optional ":"3.0.0"}),
                json!({"leaf:optional ":"3.0.0","leaf":"2.0.0"}),
            ]
            .into_iter()
            .enumerate()
            {
                let dir = root.path().join(format!("group-{i}"));
                fs::create_dir(&dir).unwrap();
                let settings = json!({"packages":[],"minimumReleaseAge":0,"overrides":overrides});
                let manifest = json!({"name":"fixture","version":"1.0.0","private":true,"optionalDependencies":{"leaf":"1.0.0"}});
                fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
                fs::write(dir.join("pnpm-workspace.yaml"), settings.to_string()).unwrap();
                let lock = native_install(&dir, &root.path().join("store"), registry, false);
                assert_eq!(
                    lock.project().unwrap()["importers"]["."]["optionalDependencies"]["leaf"]["version"],
                    "3.0.0"
                );
                lock.validate_workspace(
                    &BTreeMap::from([(".".into(), manifest)]),
                    &Default::default(),
                    &cfg(&settings),
                    &BTreeMap::new(),
                    Default::default(),
                    |_| Ok(None),
                )
                .unwrap();
            }
        },
    );
}

#[test]
#[ignore = "requires PNPM_BIN and loopback registry"]
fn authored_roles_survive_combined_extension_and_group_changes() {
    use super::generated_installs::{native_install, with_registry};
    use locksmith::{
        ConvergeOptions, MergeContext, MergeTarget, RegistryMetadata, RegistryRequest, converge,
        merge,
    };
    use std::collections::BTreeMap;
    if super::pnpm_version() < &(12, 17, 0).into() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let dual = json!({"name":"dual","version":"1.0.0","dependencies":{"leaf":"1.0.0"},
        "peerDependencies":{"leaf":"^1"}});
    let shadow = json!({"name":"shadow","version":"1.0.0","optionalDependencies":{"leaf":"^1"}});
    let cases = [
        (
            "dual",
            dual.clone(),
            json!({"overrides":{"dual>leaf:prod":"npm:replacement@latest"}}),
            "1.0.0",
        ),
        (
            "dual",
            dual.clone(),
            json!({"overrides":{"dual>leaf:peer":"-"}}),
            "1.0.0",
        ),
        (
            "shadow",
            shadow.clone(),
            json!({"overrides":{"shadow>leaf:optional":"-"},
            "packageExtensions":{"shadow":{"dependencies":{"leaf":"^2"}}}}),
            "2.0.0",
        ),
    ];
    with_registry(
        vec![
            dual,
            shadow,
            json!({"name":"leaf","version":"1.0.0"}),
            json!({"name":"leaf","version":"2.0.0"}),
            json!({"name":"replacement","version":"2.0.0"}),
        ],
        root.path(),
        |registry| {
            for (i, (name, publication, edit, root_pin)) in cases.into_iter().enumerate() {
                let manifest = if i == 0 {
                    json!({"name":"fixture","private":true,"dependencies":{name:"1.0.0","replacement":"2.0.0"}})
                } else {
                    json!({"name":"fixture","private":true,"dependencies":{name:"1.0.0","leaf":root_pin}})
                };
                let before = json!({"packages":[],"minimumReleaseAge":0,"autoInstallPeers":false});
                let mut after = before.clone();
                after
                    .as_object_mut()
                    .unwrap()
                    .extend(edit.as_object().unwrap().clone());
                let store = root.path().join("store");
                let install = |suffix: &str, settings: &Value| {
                    let dir = root.path().join(format!("role-{i}-{suffix}"));
                    fs::create_dir(&dir).unwrap();
                    fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
                    fs::write(dir.join("pnpm-workspace.yaml"), settings.to_string()).unwrap();
                    native_install(&dir, &store, registry, false)
                };
                let base = install("before", &before);
                let donor = install("after", &after);
                let doc = donor.project().unwrap();
                let key = format!("{name}@1.0.0");
                let mut evidence = RegistryMetadata::default();
                let mut publication = publication;
                publication["dist"] = json!({"integrity":doc["packages"][&key]["resolution"]["integrity"],
                "tarball":format!("{registry}/{name}/-/{name}-1.0.0.tgz")});
                evidence
                    .insert(
                        &RegistryRequest::Manifest {
                            name: name.into(),
                            version: "1.0.0".into(),
                        },
                        publication,
                        registry,
                        false,
                    )
                    .unwrap();
                if i == 0 {
                    let replacement = &doc["packages"]["replacement@2.0.0"];
                    assert!(
                        replacement["resolution"]["integrity"].is_string(),
                        "native package evidence: {:?}",
                        doc["packages"]
                    );
                    evidence.insert(&RegistryRequest::Version{name:"replacement".into(),selector:"latest".into()},
                    json!({"name":"replacement","version":"2.0.0","dist":{"integrity":replacement["resolution"]["integrity"],
                    "tarball":format!("{registry}/replacement/-/replacement-2.0.0.tgz")}}),
                    registry,false).unwrap();
                }
                let before_cfg = cfg(&before);
                let after_cfg = cfg(&after);
                let opts = ConvergeOptions {
                    baseline_configuration: Some(&before_cfg),
                    configuration: Some(&after_cfg),
                    registry: Some(&evidence),
                    ..Default::default()
                };
                let converged = converge(&base, &donor, &[], opts)
                    .unwrap_or_else(|e| panic!("case {i} converge: {e}"));
                let (left, right, left_settings, right_settings) = if i == 2 {
                    let mut l = before.clone();
                    l["packageExtensions"] = after["packageExtensions"].clone();
                    let mut r = before.clone();
                    r["overrides"] = after["overrides"].clone();
                    (install("left", &l), install("right", &r), l, r)
                } else {
                    (base.clone(), base.clone(), before.clone(), before.clone())
                };
                let left_cfg = cfg(&left_settings);
                let right_cfg = cfg(&right_settings);
                let merged = merge(
                    &base,
                    &left,
                    &right,
                    Some(&MergeContext {
                        target: MergeTarget::Ours,
                        manifests: &BTreeMap::from([(".".into(), manifest.clone())]),
                        configurations: [&before_cfg, &left_cfg, &right_cfg],
                        configuration: &after_cfg,
                        patches: &BTreeMap::new(),
                        registry: Some(&evidence),
                    }),
                )
                .unwrap_or_else(|e| panic!("case {i} merge: {e}"));
                for result in [converged, merged] {
                    for section in ["importers", "packages", "snapshots"] {
                        assert_eq!(
                            result.project().unwrap()[section],
                            doc[section],
                            "case {i} {section}"
                        );
                    }
                }
                if i == 1 {
                    assert!(
                        doc["packages"][&key]["peerDependencies"]
                            .get("leaf")
                            .is_none()
                    );
                    let mut drift = doc.clone();
                    drift["packages"][&key]["peerDependencies"]["leaf"] = "^1".into();
                    let stale = Lockfile::parse(&serde_saphyr::to_string(&drift).unwrap()).unwrap();
                    assert!(matches!(
                        converge(&base, &stale, &[], opts),
                        Err(locksmith::LockfileError::ResolutionRequired { request: None, .. })
                    ));
                }
            }
        },
    );
}

#[test]
#[ignore = "requires PNPM_BIN and loopback registry"]
fn strict_native_parent_wildcards_match_native_install() {
    use super::generated_installs::{native_install, with_registry};
    use std::collections::BTreeMap;
    let runner = super::pnpm_version();
    if runner < &"12.22.0".parse().unwrap() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    with_registry(
        vec![
            json!({"name":"leaf","version":"1.0.0"}),
            json!({"name":"leaf","version":"2.0.0"}),
        ],
        root.path(),
        |registry| {
            for (i, selector) in [">*", ">x", ">=*", "^1"].into_iter().enumerate() {
                let dir = root.path().join(format!("wildcard-{i}"));
                fs::create_dir(&dir).unwrap();
                let settings = json!({"packages":[],"minimumReleaseAge":0,"overrides":{(format!("consumer@{selector}>leaf")):"2.0.0"}});
                let manifest = json!({"name":"consumer","version":"1.0.0","private":true,"dependencies":{"leaf":"1.0.0"}});
                fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
                fs::write(dir.join("pnpm-workspace.yaml"), settings.to_string()).unwrap();
                let lock = native_install(&dir, &root.path().join("store"), registry, false);
                let expected = if i < 2 { "1.0.0" } else { "2.0.0" };
                assert_eq!(
                    lock.project().unwrap()["importers"]["."]["dependencies"]["leaf"]["version"],
                    expected,
                    "{selector} {runner}"
                );
                lock.validate_workspace(
                    &BTreeMap::from([(".".into(), manifest)]),
                    &Default::default(),
                    &cfg(&settings),
                    &BTreeMap::new(),
                    Default::default(),
                    |_| Ok(None),
                )
                .unwrap();
            }
        },
    );
}

#[test]
#[ignore = "requires PNPM_BIN and loopback registry"]
fn healthy_native_group_extensions_repair_offline_without_publication() {
    use super::generated_installs::{native_install, with_registry};
    use locksmith::{RepairContext, repair};
    use std::collections::BTreeMap;
    if super::pnpm_version() < &"12.17.0".parse().unwrap() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    with_registry(
        vec![
            json!({"name":"host","version":"1.0.0"}),
            json!({"name":"host","version":"2.0.0","optionalDependencies":{"leaf":"^1"}}),
            json!({"name":"host","version":"3.0.0","dependencies":{"leaf":"^2"}}),
            json!({"name":"leaf","version":"1.0.0"}),
            json!({"name":"leaf","version":"2.0.0"}),
        ],
        root.path(),
        |registry| {
            for (case, field, suffix, selector) in [
                ("prod", "dependencies", "prod", "2.0.0"),
                ("optional-only-rule", "dependencies", "optional", "2.0.0"),
                ("peer-range", "dependencies", "prod", "2.0.0"),
                ("peer-promotion", "dependencies", "prod", "2.0.0"),
                ("prod-remove", "dependencies", "prod", "-"),
                ("optional-remove", "optionalDependencies", "optional", "-"),
                (
                    "duplicate-optional-remove",
                    "optionalDependencies",
                    "optional",
                    "-",
                ),
                ("shadow", "dependencies", "prod", "2.0.0"),
                ("ranged-prod", "dependencies", "@^1:prod", "2.0.0"),
                ("shadow-range", "dependencies", "@^1:prod", "1.0.0"),
                ("optional", "optionalDependencies", "optional", "2.0.0"),
                (
                    "ranged-optional",
                    "optionalDependencies",
                    "@^1:optional",
                    "2.0.0",
                ),
                ("tag", "dependencies", "prod", "npm:leaf@latest"),
                ("file", "dependencies", "prod", "file:vendor/leaf"),
                ("archive", "dependencies", "prod", "file:vendor/leaf.tgz"),
            ] {
                let dir = root.path().join(case);
                fs::create_dir(&dir).unwrap();
                if case == "file" {
                    fs::create_dir_all(dir.join("vendor/leaf")).unwrap();
                    fs::write(
                        dir.join("vendor/leaf/package.json"),
                        json!({"name":"leaf","version":"2.0.0"}).to_string(),
                    )
                    .unwrap();
                }
                if case == "archive" {
                    fs::create_dir_all(dir.join("vendor/package")).unwrap();
                    fs::write(
                        dir.join("vendor/package/package.json"),
                        json!({"name":"leaf","version":"2.0.0"}).to_string(),
                    )
                    .unwrap();
                    let status = std::process::Command::new("tar")
                        .current_dir(dir.join("vendor"))
                        .args(["-czf", "leaf.tgz", "package"])
                        .status()
                        .unwrap();
                    assert!(status.success());
                }
                let rule = if suffix.starts_with('@') {
                    format!("host>leaf{suffix}")
                } else {
                    format!("host>leaf:{suffix}")
                };
                let mut settings = json!({"packages":[],"minimumReleaseAge":0,"overrides":{rule:selector},"packageExtensions":{"host":{(field):{"leaf":"^1"}}}});
                if case == "duplicate-optional-remove" {
                    settings["packageExtensions"]["host"]["dependencies"] = json!({"leaf":"^2"});
                } else if case == "peer-range" {
                    settings["overrides"]["host>leaf:peer"] = json!("^3");
                } else if case == "peer-promotion" {
                    settings["overrides"]["host>leaf:peer"] = json!("npm:leaf@2.0.0");
                }
                let host = match case {
                    "shadow" => "2.0.0",
                    "shadow-range" => "3.0.0",
                    _ => "1.0.0",
                };
                let manifest = json!({"name":"fixture","version":"1.0.0","private":true,"dependencies":{"host":host}});
                fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
                fs::write(dir.join("pnpm-workspace.yaml"), settings.to_string()).unwrap();
                let lock = native_install(&dir, &root.path().join("store"), registry, false);
                let snapshot = &lock.project().unwrap()["snapshots"][format!("host@{host}")];
                if case.ends_with("-remove") {
                    assert!(snapshot["dependencies"].get("leaf").is_none());
                    assert!(snapshot["optionalDependencies"].get("leaf").is_none());
                } else if case == "shadow" {
                    assert_eq!(snapshot["optionalDependencies"]["leaf"], "2.0.0");
                } else if case == "optional-only-rule" {
                    assert_eq!(snapshot["dependencies"]["leaf"], "1.0.0");
                } else {
                    let pin = snapshot[field]["leaf"].as_str().unwrap();
                    if matches!(case, "file" | "archive") {
                        assert!(pin.starts_with(selector), "{pin}");
                    } else {
                        assert!(pin.ends_with("2.0.0"), "{pin}");
                    }
                }
                let original = fs::read_to_string(dir.join("pnpm-lock.yaml")).unwrap();
                let configuration = cfg(&settings);
                let context = RepairContext {
                    manifests: &BTreeMap::from([(".".into(), manifest)]),
                    configuration: &configuration,
                    patches: &BTreeMap::new(),
                    parents: &[],
                    registry: None,
                    no_orphans: false,
                };
                let repaired = repair(&original, &context);
                if case == "peer-promotion" {
                    assert!(matches!(
                        repaired,
                        Err(locksmith::LockfileError::ResolutionRequired {
                            request: Some(_),
                            ..
                        })
                    ));
                } else {
                    assert_eq!(
                        repaired.unwrap().to_yaml(Default::default()).unwrap(),
                        original
                    );
                }
            }
        },
    );
}

#[test]
#[ignore = "requires PNPM_BIN and loopback registry"]
fn optional_override_reuses_native_local_artifact_without_final_host_snapshot() {
    use super::generated_installs::{native_install, with_registry};
    use locksmith::{
        ConvergeOptions, MergeContext, MergeTarget, RegistryMetadata, RegistryRequest, converge,
        merge,
    };
    use std::collections::BTreeMap;
    if super::pnpm_version() < &"12.17.0".parse().unwrap() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    with_registry(
        vec![
            json!({"name":"host","version":"1.0.0","optionalDependencies":{"leaf":"^1"}}),
            json!({"name":"host","version":"2.0.0","dependencies":{"leaf":"^1"}}),
            json!({"name":"leaf","version":"1.0.0"}),
        ],
        root.path(),
        |registry| {
            for (group, role, host) in [
                ("optionalDependencies", "optional", "1.0.0"),
                ("dependencies", "prod", "2.0.0"),
            ] {
                for (case, file) in [("directory", "vendor/leaf"), ("archive", "vendor/leaf.tgz")] {
                    let dir = root.path().join(format!("{role}-{case}"));
                    fs::create_dir_all(dir.join("vendor/leaf")).unwrap();
                    fs::write(
                        dir.join("vendor/leaf/package.json"),
                        json!({"name":"leaf","version":"2.0.0"}).to_string(),
                    )
                    .unwrap();
                    if case == "archive" {
                        fs::rename(dir.join("vendor/leaf"), dir.join("vendor/package")).unwrap();
                        let status = std::process::Command::new("tar")
                            .current_dir(dir.join("vendor"))
                            .args(["-czf", "leaf.tgz", "package"])
                            .status()
                            .unwrap();
                        assert!(status.success());
                    }
                    let selector = format!("file:{file}");
                    let manifest = json!({"name":"fixture","version":"1.0.0","private":true,"dependencies":{"host":host,"local-leaf":selector}});
                    fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
                    let rule = format!("host>leaf:{role}");
                    let key = format!("host@{host}");
                    let before =
                        json!({"packages":[],"minimumReleaseAge":0,"overrides":{(&rule):"^1"}});
                    let after =
                        json!({"packages":[],"minimumReleaseAge":0,"overrides":{(&rule):selector}});
                    let install = |settings: &Value| {
                        fs::write(dir.join("pnpm-workspace.yaml"), settings.to_string()).unwrap();
                        native_install(&dir, &root.path().join("store"), registry, false)
                    };
                    let old = install(&before);
                    let donor = install(&after);
                    assert_ne!(
                        old.project().unwrap()["snapshots"][&key],
                        donor.project().unwrap()["snapshots"][&key]
                    );
                    let mut evidence = RegistryMetadata::default();
                    evidence.insert(&RegistryRequest::Manifest{name:"host".into(),version:host.into()},json!({"name":"host","version":host,(group):{"leaf":"^1"},"dist":{"integrity":old.project().unwrap()["packages"][&key]["resolution"]["integrity"],"tarball":format!("{registry}/host/-/host-{host}.tgz")}}),registry,false).unwrap();
                    let before_cfg = cfg(&before);
                    let after_cfg = cfg(&after);
                    let context = MergeContext {
                        target: MergeTarget::Ours,
                        manifests: &BTreeMap::from([(".".into(), manifest)]),
                        configurations: [&before_cfg; 3],
                        configuration: &after_cfg,
                        patches: &BTreeMap::new(),
                        registry: Some(&evidence),
                    };
                    let actual = merge(&old, &old, &old, Some(&context)).unwrap();
                    assert_eq!(
                        actual.project().unwrap()["snapshots"][&key],
                        donor.project().unwrap()["snapshots"][&key],
                        "{case}"
                    );
                    actual.validate(Default::default()).unwrap();
                    let converged = converge(
                        &old,
                        &donor,
                        &[],
                        ConvergeOptions {
                            baseline_configuration: Some(&before_cfg),
                            configuration: Some(&after_cfg),
                            registry: Some(&evidence),
                            ..Default::default()
                        },
                    )
                    .unwrap();
                    assert_eq!(
                        converged.project().unwrap()["snapshots"][&key],
                        donor.project().unwrap()["snapshots"][&key],
                        "{case}"
                    );
                }
            }
        },
    );
}

#[test]
#[ignore = "requires PNPM_BIN and loopback registry"]
fn native_dual_role_tag_context_evidence() {
    use super::generated_installs::{native_install, with_registry};
    use locksmith::{ConvergeOptions, RegistryMetadata, RegistryRequest, converge};
    use std::collections::BTreeMap;
    if super::pnpm_version() < &"12.17.0".parse().unwrap() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let publication = json!({"name":"host","version":"1.0.0","dependencies":{"leaf":"latest"},"peerDependencies":{"a":"*","leaf":"*"}});
    with_registry(
        vec![
            publication.clone(),
            json!({"name":"a","version":"1.0.0"}),
            json!({"name":"leaf","version":"1.0.0"}),
        ],
        root.path(),
        |registry| {
            let mut contexts = Vec::new();
            for (case, expose) in [("local", false), ("external", true)] {
                let mut manifest = json!({"name":"fixture","private":true,"dependencies":{"host":"1.0.0","a":"1.0.0"}});
                if expose {
                    manifest["dependencies"]["leaf"] = "1.0.0".into();
                }
                let before = json!({"packages":[],"minimumReleaseAge":0,"autoInstallPeers":false,"peersSuffixMaxLength":4,"overrides":{"host>leaf:prod":"latest"},"packageExtensions":{"host":{"dependencies":{"leaf":"^1"}}}});
                let mut after = before.clone();
                after["overrides"]["host>leaf:peer"] = "*".into();
                after["packageExtensions"]["host"]["dependencies"]["leaf"] = "^2".into();
                let install = |suffix: &str, settings: &Value| {
                    let dir = root.path().join(format!("{case}-{suffix}"));
                    fs::create_dir(&dir).unwrap();
                    fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
                    fs::write(dir.join("pnpm-workspace.yaml"), settings.to_string()).unwrap();
                    native_install(&dir, &root.path().join("store"), registry, false)
                };
                let base = install("base", &before);
                let donor = install("donor", &after);
                for (input, config) in [(&base, &before), (&donor, &after)] {
                    let rendered = input.to_yaml(Default::default()).unwrap();
                    let repaired = locksmith::repair(
                        &rendered,
                        &locksmith::RepairContext {
                            manifests: &BTreeMap::from([(".".into(), manifest.clone())]),
                            configuration: &cfg(config),
                            patches: &BTreeMap::new(),
                            parents: &[],
                            registry: None,
                            no_orphans: false,
                        },
                    )
                    .unwrap_or_else(|error| panic!("{case}: {error}"));
                    assert_eq!(repaired.to_yaml(Default::default()).unwrap(), rendered);
                }
                let expected = donor.project().unwrap();
                assert_eq!(base.project().unwrap()["snapshots"], expected["snapshots"]);
                contexts
                    .push(expected["importers"]["."]["dependencies"]["host"]["version"].clone());
                let mut manifest = publication.clone();
                manifest["dist"] = json!({"integrity":expected["packages"]["host@1.0.0"]["resolution"]["integrity"],"tarball":format!("{registry}/host/-/host-1.0.0.tgz")});
                let mut evidence = RegistryMetadata::default();
                evidence
                    .insert(
                        &RegistryRequest::Manifest {
                            name: "host".into(),
                            version: "1.0.0".into(),
                        },
                        manifest,
                        registry,
                        false,
                    )
                    .unwrap();
                let before_cfg = cfg(&before);
                let after_cfg = cfg(&after);
                let actual = converge(
                    &base,
                    &donor,
                    &[],
                    ConvergeOptions {
                        baseline_configuration: Some(&before_cfg),
                        configuration: Some(&after_cfg),
                        registry: Some(&evidence),
                        ..Default::default()
                    },
                )
                .unwrap_or_else(|e| panic!("{case}: {e}"));
                for section in ["importers", "packages", "snapshots"] {
                    assert_eq!(
                        actual.project().unwrap()[section],
                        expected[section],
                        "{case}: {section}"
                    );
                }
            }
            assert_ne!(
                contexts[0], contexts[1],
                "native local fallback and external peer must have distinct identities"
            );
        },
    );
}

#[test]
#[ignore = "requires PNPM_BIN and loopback registry"]
fn native_duplicate_ordinary_selector_and_storage_group_contract() {
    use super::generated_installs::{native_install, with_registry};
    use locksmith::{
        ConvergeOptions, MergeContext, MergeTarget, RegistryMetadata, RegistryRequest, converge,
        merge,
    };
    use std::collections::BTreeMap;
    if super::pnpm_version() < &"12.17.0".parse().unwrap() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let host = json!({"name":"host","version":"1.0.0","optionalDependencies":{"leaf":"^1"}});
    with_registry(
        vec![
            host.clone(),
            json!({"name":"leaf","version":"1.0.0"}),
            json!({"name":"leaf","version":"2.0.0"}),
        ],
        root.path(),
        |registry| {
            for (role, selector, expected) in [
                ("prod", "2.0.0", Some("2.0.0")),
                ("optional", "2.0.0", Some("1.0.0")),
                ("prod", "-", Some("1.0.0")),
                ("optional", "-", None),
            ] {
                let case = format!("{role}-{selector}");
                let manifest = json!({"name":"fixture","private":true,"dependencies":{"host":"1.0.0","available":"npm:leaf@2.0.0"}});
                let before = json!({"packages":[],"minimumReleaseAge":0,"packageExtensions":{"host":{"dependencies":{"leaf":"^1"}}}});
                let mut after = before.clone();
                after["overrides"] = json!({format!("host>leaf:{role}"):selector});
                let install = |suffix: &str, settings: &Value| {
                    let dir = root.path().join(format!("{case}-{suffix}"));
                    fs::create_dir(&dir).unwrap();
                    fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
                    fs::write(dir.join("pnpm-workspace.yaml"), settings.to_string()).unwrap();
                    native_install(&dir, &root.path().join("store"), registry, false)
                };
                let base = install("base", &before);
                let donor = install("donor", &after);
                let target = donor.project().unwrap();
                assert_eq!(
                    target["snapshots"]["host@1.0.0"]["optionalDependencies"]["leaf"].as_str(),
                    expected,
                    "{case}"
                );
                assert!(
                    target["snapshots"]["host@1.0.0"]["dependencies"]
                        .get("leaf")
                        .is_none(),
                    "{case}"
                );
                let mut publication = host.clone();
                publication["dist"] = json!({"integrity":target["packages"]["host@1.0.0"]["resolution"]["integrity"],"tarball":format!("{registry}/host/-/host-1.0.0.tgz")});
                let mut evidence = RegistryMetadata::default();
                evidence
                    .insert(
                        &RegistryRequest::Manifest {
                            name: "host".into(),
                            version: "1.0.0".into(),
                        },
                        publication,
                        registry,
                        false,
                    )
                    .unwrap();
                let before_cfg = cfg(&before);
                let after_cfg = cfg(&after);
                let actual = converge(
                    &base,
                    &donor,
                    &[],
                    ConvergeOptions {
                        baseline_configuration: Some(&before_cfg),
                        configuration: Some(&after_cfg),
                        registry: Some(&evidence),
                        ..Default::default()
                    },
                )
                .unwrap_or_else(|e| panic!("{case} converge: {e}"));
                let merged = merge(
                    &base,
                    &base,
                    &base,
                    Some(&MergeContext {
                        target: MergeTarget::Ours,
                        manifests: &BTreeMap::from([(".".into(), manifest)]),
                        configurations: [&before_cfg; 3],
                        configuration: &after_cfg,
                        patches: &BTreeMap::new(),
                        registry: Some(&evidence),
                    }),
                )
                .unwrap_or_else(|e| panic!("{case} merge: {e}"));
                for actual in [actual, merged] {
                    assert_eq!(
                        actual.project().unwrap()["snapshots"]["host@1.0.0"],
                        target["snapshots"]["host@1.0.0"],
                        "{case}"
                    );
                }
            }
        },
    );
}

#[test]
#[ignore = "requires PNPM_BIN and loopback registry"]
fn native_extension_duplicate_keeps_authored_role_during_convergence() {
    use super::generated_installs::{native_install, with_registry};
    use locksmith::{ConvergeOptions, converge};
    if super::pnpm_version() < &"12.17.0".parse().unwrap() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    with_registry(
        vec![
            json!({"name":"host","version":"1.0.0"}),
            json!({"name":"leaf","version":"1.0.0"}),
            json!({"name":"leaf","version":"2.0.0"}),
            json!({"name":"leaf","version":"3.0.0"}),
        ],
        root.path(),
        |registry| {
            let before =
                json!({"packages":[],"minimumReleaseAge":0,"overrides":{"host>leaf:prod":"3.0.0"}});
            let mut after = before.clone();
            after["packageExtensions"] = json!({"host":{"dependencies":{"leaf":"1.0.0"},"optionalDependencies":{"leaf":"2.0.0"}}});
            let manifest = json!({"name":"fixture","private":true,"dependencies":{"host":"1.0.0"}});
            let install = |id: &str, settings: &Value| {
                let dir = root.path().join(id);
                fs::create_dir(&dir).unwrap();
                fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
                fs::write(dir.join("pnpm-workspace.yaml"), settings.to_string()).unwrap();
                native_install(&dir, &root.path().join("store"), registry, false)
            };
            let base = install("base", &before);
            let donor = install("donor", &after);
            let expected = donor.project().unwrap();
            assert_eq!(
                expected["snapshots"]["host@1.0.0"]["optionalDependencies"]["leaf"],
                "3.0.0"
            );
            let before = cfg(&before);
            let after = cfg(&after);
            let result = converge(
                &base,
                &donor,
                &[],
                ConvergeOptions {
                    baseline_configuration: Some(&before),
                    configuration: Some(&after),
                    ..Default::default()
                },
            )
            .unwrap();
            assert_eq!(result.project(), donor.project());
        },
    );
}

#[test]
#[ignore = "requires PNPM_BIN and loopback registry"]
fn native_extension_addition_selects_existing_workspace_link() {
    use super::generated_installs::{native_install, with_registry};
    use locksmith::{MergeContext, MergeTarget, merge};
    use std::collections::BTreeMap;
    if super::pnpm_version() < &"12.17.0".parse().unwrap() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    with_registry(
        vec![json!({"name":"host","version":"1.0.0"})],
        root.path(),
        |registry| {
            let before = json!({"packages":["local"],"minimumReleaseAge":0,"overrides":{"host>leaf:prod":"link:local"},"packageExtensions":{"unrelated":{"dependencies":{"leaf":"^1"}}}});
            let mut after = before.clone();
            after["packageExtensions"]["host"] = json!({"dependencies":{"leaf":"^1"}});
            let manifest = json!({"name":"fixture","private":true,"dependencies":{"host":"1.0.0"}});
            let local = json!({"name":"leaf","version":"1.0.0"});
            let install = |suffix: &str, settings: &Value| {
                let dir = root.path().join(suffix);
                fs::create_dir_all(dir.join("local")).unwrap();
                fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
                fs::write(dir.join("local/package.json"), local.to_string()).unwrap();
                fs::write(dir.join("pnpm-workspace.yaml"), settings.to_string()).unwrap();
                native_install(&dir, &root.path().join("store"), registry, false)
            };
            let base = install("base", &before);
            let donor = install("donor", &after);
            let before_cfg = cfg(&before);
            let after_cfg = cfg(&after);
            let output = merge(
                &base,
                &base,
                &base,
                Some(&MergeContext {
                    target: MergeTarget::Ours,
                    manifests: &BTreeMap::from([(".".into(), manifest), ("local".into(), local)]),
                    configurations: [&before_cfg; 3],
                    configuration: &after_cfg,
                    patches: &BTreeMap::new(),
                    registry: None,
                }),
            )
            .unwrap();
            assert_eq!(
                output.project().unwrap()["snapshots"]["host@1.0.0"],
                donor.project().unwrap()["snapshots"]["host@1.0.0"]
            );
        },
    );
}

#[test]
#[ignore = "requires PNPM_BIN"]
fn native_local_parent_retains_checked_optional_omission() {
    use super::generated_installs::{native_install, with_registry};
    use locksmith::{ConvergeOptions, converge};
    if super::pnpm_version() < &"12.17.0".parse().unwrap() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    with_registry(
        vec![json!({"name":"leaf","version":"2.0.0"})],
        root.path(),
        |registry| {
            let before = json!({"packages":[],"minimumReleaseAge":0});
            let mut after = before.clone();
            after["overrides"] = json!({"leaf:optional":"2.0.0"});
            let manifest = json!({"name":"fixture","private":true,"dependencies":{"local":"file:vendor/local"}});
            let install = |id: &str, settings: &Value| {
                let dir = root.path().join(id);
                fs::create_dir_all(dir.join("vendor/local")).unwrap();
                fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
                fs::write(
                    dir.join("vendor/local/package.json"),
                    json!({"name":"local","version":"1.0.0"}).to_string(),
                )
                .unwrap();
                fs::write(dir.join("pnpm-workspace.yaml"), settings.to_string()).unwrap();
                native_install(&dir, &root.path().join("store"), registry, false)
            };
            let base = install("before", &before);
            let donor = install("after", &after);
            assert_eq!(
                base.project().unwrap()["snapshots"],
                donor.project().unwrap()["snapshots"]
            );
            let b = cfg(&before);
            let a = cfg(&after);
            let result = converge(
                &base,
                &donor,
                &[],
                ConvergeOptions {
                    baseline_configuration: Some(&b),
                    configuration: Some(&a),
                    ..Default::default()
                },
            )
            .unwrap();
            assert_eq!(result.project(), donor.project());
            let mut ranged = after;
            ranged["overrides"] = json!({"local@^1>leaf:optional":"2.0.0"});
            let ranged_donor = install("ranged", &ranged);
            let ranged_config = cfg(&ranged);
            let result = converge(
                &base,
                &ranged_donor,
                &[],
                ConvergeOptions {
                    baseline_configuration: Some(&b),
                    configuration: Some(&ranged_config),
                    ..Default::default()
                },
            )
            .unwrap();
            assert_eq!(result.project(), ranged_donor.project());
        },
    );
}

#[test]
#[ignore = "requires PNPM_BIN and loopback registry"]
fn native_neutral_patch_keeps_qualified_override_publication_evidence() {
    use super::generated_installs::{native_install, with_registry};
    use locksmith::{MergeContext, MergeTarget, RegistryMetadata, RegistryRequest, merge};
    use std::collections::BTreeMap;
    if super::pnpm_version() < &"12.17.0".parse().unwrap() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let publication = json!({"name":"host","version":"1.0.0","dependencies":{"leaf":"^1"}});
    let patch = "diff --git a/marker.txt b/marker.txt\nnew file mode 100644\n--- /dev/null\n+++ b/marker.txt\n@@ -0,0 +1 @@\n+neutral marker\n";
    with_registry(
        vec![
            publication.clone(),
            json!({"name":"leaf","version":"1.0.0"}),
            json!({"name":"leaf","version":"2.0.0"}),
        ],
        root.path(),
        |registry| {
            let before = json!({"packages":[],"minimumReleaseAge":0,"patchedDependencies":{"host@1.0.0":"host.patch"}});
            let mut after = before.clone();
            after["overrides"] = json!({"host>leaf@^1":"2.0.0"});
            let root_manifest = json!({"name":"fixture","private":true,"dependencies":{"host":"1.0.0","available":"npm:leaf@2.0.0"}});
            let install = |id: &str, settings: &Value| {
                let dir = root.path().join(id);
                fs::create_dir(&dir).unwrap();
                fs::write(dir.join("package.json"), root_manifest.to_string()).unwrap();
                fs::write(dir.join("pnpm-workspace.yaml"), settings.to_string()).unwrap();
                fs::write(dir.join("host.patch"), patch).unwrap();
                native_install(&dir, &root.path().join("store"), registry, false)
            };
            let base = install("before", &before);
            let donor = install("after", &after);
            let mut publication = publication.clone();
            publication["dist"] = json!({"integrity":base.project().unwrap()["packages"]["host@1.0.0"]["resolution"]["integrity"],"tarball":format!("{registry}/host/-/host-1.0.0.tgz")});
            let mut evidence = RegistryMetadata::default();
            evidence
                .insert(
                    &RegistryRequest::Manifest {
                        name: "host".into(),
                        version: "1.0.0".into(),
                    },
                    publication,
                    registry,
                    false,
                )
                .unwrap();
            let b = cfg(&before);
            let a = cfg(&after);
            let result = merge(
                &base,
                &base,
                &base,
                Some(&MergeContext {
                    target: MergeTarget::Ours,
                    manifests: &BTreeMap::from([(".".into(), root_manifest)]),
                    configurations: [&b; 3],
                    configuration: &a,
                    patches: &BTreeMap::from([("host.patch".into(), patch.into())]),
                    registry: Some(&evidence),
                }),
            )
            .unwrap();
            for field in ["importers", "packages", "snapshots"] {
                assert_eq!(
                    result.project().unwrap()[field],
                    donor.project().unwrap()[field],
                    "{field}"
                );
            }
        },
    );
}

#[test]
#[ignore = "requires PNPM_BIN and loopback registry"]
fn native_ignored_optional_extension_is_preserved_with_an_ordinary_duplicate() {
    use super::generated_installs::{native_install, with_registry};
    use locksmith::{ConvergeOptions, RepairContext, converge, repair};
    use std::collections::BTreeMap;

    if super::pnpm_version().major() < 12 {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let settings = json!({
        "packages": [],
        "minimumReleaseAge": 0,
        "ignoredOptionalDependencies": ["leaf"],
        "overrides": {"host>leaf": "2.0.0"},
        "packageExtensions": {
            "host": {"dependencies": {"leaf": "^1"}, "optionalDependencies": {"leaf": "^1"}}
        }
    });
    with_registry(
        vec![
            json!({"name": "host", "version": "1.0.0"}),
            json!({"name": "leaf", "version": "2.0.0"}),
        ],
        root.path(),
        |registry| {
            for (qualified, independently_locked) in
                [(false, false), (false, true), (true, false), (true, true)]
            {
                if qualified && super::pnpm_version() < &"12.17.0".parse().unwrap() {
                    continue;
                }
                let mut settings = settings.clone();
                if qualified {
                    settings["overrides"] = json!({"host>leaf:prod": "2.0.0"});
                }
                let config = cfg(&settings);
                let dir = root
                    .path()
                    .join(format!("{qualified}-{independently_locked}"));
                fs::create_dir(&dir).unwrap();
                let mut manifest = json!({
                    "name": "fixture", "private": true, "dependencies": {"host": "1.0.0"}
                });
                if independently_locked {
                    manifest["dependencies"]["leaf"] = json!("2.0.0");
                }
                fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
                fs::write(dir.join("pnpm-workspace.yaml"), settings.to_string()).unwrap();
                let installed = native_install(&dir, &root.path().join("store"), registry, false);
                let original = fs::read_to_string(dir.join("pnpm-lock.yaml")).unwrap();
                let host = &installed.project().unwrap()["snapshots"]["host@1.0.0"];
                assert!(host["dependencies"].get("leaf").is_none());
                assert!(host["optionalDependencies"].get("leaf").is_none());
                let repaired = repair(
                    &original,
                    &RepairContext {
                        manifests: &BTreeMap::from([(".".into(), manifest)]),
                        configuration: &config,
                        patches: &BTreeMap::new(),
                        parents: &[],
                        registry: None,
                        no_orphans: false,
                    },
                )
                .unwrap();
                assert_eq!(repaired.to_yaml(Default::default()).unwrap(), original);
                let converged = converge(
                    &installed,
                    &installed,
                    &[],
                    ConvergeOptions {
                        baseline_configuration: Some(&config),
                        configuration: Some(&config),
                        ..Default::default()
                    },
                )
                .unwrap();
                assert_eq!(converged.to_yaml(Default::default()).unwrap(), original);
            }
        },
    );
}

#[test]
#[ignore = "requires PNPM_BIN and loopback registry"]
fn skipped_extension_publication_retains_the_installed_parent_artifact() {
    use super::generated_installs::{native_install, with_registry};
    use locksmith::{ConvergeOptions, LockfileError, RegistryMetadata, RunnerSemantics, converge};
    let root = tempfile::tempdir().unwrap();
    let grouped =
        RunnerSemantics::for_version(Some(super::pnpm_version())).extended_override_selectors();
    let selector = if grouped {
        "host>leaf:prod"
    } else {
        "host>leaf"
    };
    let settings = json!({"packages":[],"minimumReleaseAge":0,"packageExtensions":{"host":{"dependencies":{"leaf":"^1"}}},
        "overrides":{(selector):"1.0.0"}});
    // Older runners read these settings from the root manifest.
    let manifest = json!({"name":"sample","private":true,"dependencies":{"host":"1.0.0"},
        "pnpm":{"overrides":settings["overrides"],"packageExtensions":settings["packageExtensions"]}});
    let mut locks = Vec::new();
    for artifact in ["one", "two"] {
        let dir = root.path().join(artifact);
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
        fs::write(dir.join("pnpm-workspace.yaml"), settings.to_string()).unwrap();
        with_registry(
            vec![
                json!({"name":"host","version":"1.0.0","description":artifact,"dependencies":{"leaf":"^1"}}),
                json!({"name":"leaf","version":"1.0.0"}),
            ],
            &dir,
            |registry| {
                let store = dir.join("store");
                let source = native_install(&dir, &store, registry, false);
                let frozen = native_install(&dir, &store, registry, true);
                assert_eq!(source.project(), frozen.project());
                assert_eq!(
                    source.project().unwrap()["overrides"],
                    settings["overrides"]
                );
                locks.push(source);
            },
        );
    }
    let release = "host@1.0.0";
    let packages = |lock: &Lockfile| lock.project().unwrap()["packages"][release].clone();
    assert_ne!(packages(&locks[0]), packages(&locks[1]));
    assert_eq!(
        locks[0].project().unwrap()["snapshots"][release],
        locks[1].project().unwrap()["snapshots"][release]
    );
    let config = cfg(&settings);
    let mut unavailable = RegistryMetadata::default();
    unavailable.skip_manifest("host", "1.0.0");
    let options = ConvergeOptions {
        configuration: Some(&config),
        baseline_configuration: Some(&config),
        registry: Some(&unavailable),
        ..Default::default()
    };
    assert_eq!(
        packages(&converge(&locks[0], &locks[0], &[], options).unwrap()),
        packages(&locks[0])
    );
    let different = converge(&locks[0], &locks[1], &[], options);
    if grouped {
        match different {
            Ok(result) => assert_eq!(packages(&result), packages(&locks[1])),
            Err(error) => assert!(
                matches!(error, LockfileError::ResolutionRequired { .. }),
                "{error}"
            ),
        }
    } else {
        // A fixed ordinary override can reuse the compatible baseline directly.
        assert_eq!(packages(&different.unwrap()), packages(&locks[0]));
    }
}
