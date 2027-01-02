use super::{
    cfg,
    generated_installs::{native_install, with_registry},
    pnpm_version,
};
use locksmith::{
    ConvergeOptions, Lockfile, ManifestChange, MergeContext, MergeTarget, RegistryMetadata,
    RegistryRequest, converge, merge,
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs, path::Path};

fn workspace(dir: &Path, settings: &Value, stable: bool, added: bool) -> BTreeMap<String, Value> {
    fs::create_dir_all(dir).unwrap();
    fs::write(
        dir.join("pnpm-workspace.yaml"),
        serde_saphyr::to_string(settings).unwrap(),
    )
    .unwrap();
    let mut manifests = BTreeMap::from([
        (".".into(), json!({"name":"root","private":true})),
        (
            "apps/stable".into(),
            json!({"name":"stable","private":true}),
        ),
        (
            "apps/feature".into(),
            json!({"name":"feature","private":true}),
        ),
    ]);
    if stable {
        manifests.get_mut("apps/stable").unwrap()["dependencies"] = json!({"widget":"1.0.0"});
    }
    if added {
        manifests.get_mut("apps/feature").unwrap()["dependencies"] = json!({"suite":"1.0.0"});
    }
    for (id, manifest) in &manifests {
        let app = dir.join(id);
        fs::create_dir_all(&app).unwrap();
        fs::write(app.join("package.json"), manifest.to_string()).unwrap();
    }
    manifests
}

fn installed_package(parent: &Path, name: &str) -> (std::path::PathBuf, Value) {
    let path = parent.join(name).canonicalize().unwrap();
    let manifest = serde_json::from_slice(&fs::read(path.join("package.json")).unwrap()).unwrap();
    (path, manifest)
}

#[test]
#[ignore = "requires PNPM_BIN and tar"]
fn convergence_keeps_pnpms_deduplication_below_an_auto_installed_peer() {
    if pnpm_version() < &(12, 31, 0).into() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let store = root.join("store");
    with_registry(
        vec![
            json!({"name":"leaf","version":"1.0.0"}),
            json!({"name":"leaf","version":"1.1.0"}),
            json!({"name":"bumper","version":"1.0.0","dependencies":{"leaf":"1.0.0"}}),
            json!({"name":"bumper","version":"2.0.0","dependencies":{"leaf":"1.1.0"}}),
            json!({"name":"wrapper","version":"1.0.0","dependencies":{"leaf":"^1"}}),
            json!({"name":"engine","version":"1.0.0","dependencies":{"wrapper":"1.0.0"}}),
            json!({"name":"plugin","version":"1.0.0","peerDependencies":{"engine":"1.0.0"}}),
        ],
        root,
        |registry| {
            for format in ["v9", "v13"] {
                let dir = root.join(format);
                let settings = json!({"registry":registry,"packages":["a","b"],"minimumReleaseAge":0,
                    "lockfile":{"format":format},"autoDedupe":true});
                for name in ["a", "b"] {
                    fs::create_dir_all(dir.join(name)).unwrap();
                }
                fs::write(
                    dir.join("pnpm-workspace.yaml"),
                    serde_saphyr::to_string(&settings).unwrap(),
                )
                .unwrap();
                fs::write(dir.join("package.json"), r#"{"private":true}"#).unwrap();
                let install = |frozen| native_install(&dir, &store, registry, frozen);
                let bump = |version: &str| {
                    let manifest = json!({"name":"b","dependencies":{"bumper":version}});
                    fs::write(dir.join("b/package.json"), manifest.to_string()).unwrap();
                    manifest
                };
                let before = bump("1.0.0");
                fs::write(dir.join("a/package.json"), r#"{"name":"a"}"#).unwrap();
                install(false);
                // The newly installed peer can reuse the existing leaf.
                fs::write(
                    dir.join("a/package.json"),
                    r#"{"name":"a","dependencies":{"plugin":"1.0.0"}}"#,
                )
                .unwrap();
                let base = install(false);
                assert_eq!(
                    base.project().unwrap()["snapshots"]["wrapper@1.0.0"]["dependencies"]["leaf"],
                    "1.0.0"
                );
                let after = bump("2.0.0");
                let native = install(false);
                let config = cfg(&settings);
                let result = converge(
                    &base,
                    &native,
                    &[ManifestChange {
                        importer: "b",
                        before: Some(&before),
                        after: Some(&after),
                    }],
                    ConvergeOptions {
                        configuration: Some(&config),
                        ..Default::default()
                    },
                )
                .unwrap();
                fs::write(
                    dir.join("pnpm-lock.yaml"),
                    result.to_yaml(Default::default()).unwrap(),
                )
                .unwrap();
                let frozen = install(true);
                assert!(
                    frozen.project().unwrap()["packages"]
                        .get("leaf@1.0.0")
                        .is_none()
                );
                for parent in ["wrapper@1.0.0", "bumper@2.0.0"] {
                    assert_eq!(
                        frozen.project().unwrap()["snapshots"][parent]["dependencies"]["leaf"],
                        "1.1.0"
                    );
                }
                assert!(install(false).documents_equal(&frozen));
            }
        },
    );
}

#[test]
#[ignore = "requires PNPM_BIN and tar"]
fn compatible_auto_peers_in_new_subtrees_install_the_existing_provider_and_its_children() {
    let version = pnpm_version();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let store = root.join("store");
    with_registry(
        vec![
            json!({"name":"leaf","version":"1.0.0"}),
            json!({"name":"leaf","version":"2.0.0"}),
            json!({"name":"engine","version":"3.0.0"}),
            json!({"name":"host","version":"1.0.0","dependencies":{"leaf":"1.0.0"},"peerDependencies":{"engine":"^3"}}),
            json!({"name":"host","version":"2.0.0","dependencies":{"leaf":"2.0.0"},"peerDependencies":{"engine":"^3"}}),
            json!({"name":"widget","version":"1.0.0","peerDependencies":{"host":"^1"}}),
            json!({"name":"widget","version":"2.0.0","peerDependencies":{"host":"*"}}),
            // With autoInstallPeers the peer declaration shadows this same-name ordinary dependency.
            json!({"name":"addon","version":"1.0.0","dependencies":{"host":"2.0.0"},"peerDependencies":{"host":"*"}}),
            json!({"name":"suite","version":"1.0.0","dependencies":{"widget":"2.0.0","addon":"1.0.0"}}),
        ],
        root,
        |registry| {
            let formats: &[(&str, bool)] = if version.major() >= 13 {
                &[("v13", false)]
            } else if (version.major(), version.minor()) >= (12, 19) {
                &[("v9", false), ("v9", true), ("v13", false), ("v13", true)]
            } else if (version.major(), version.minor()) >= (10, 33) {
                &[("v9", false), ("v9", true)]
            } else {
                &[("v9", false)]
            };
            for &(format, flat) in formats {
                let mut settings =
                    json!({"packages":["apps/*"],"registry":registry,"minimumReleaseAge":0});
                if flat {
                    settings["dedupePeers"] = true.into();
                }
                if format == "v13" && version.major() == 12 {
                    settings["lockfile"] = json!({"format":format});
                }
                let config = cfg(&settings);
                let branch = |name, stable, added| {
                    let dir = root.join(format!("{format}-{flat}-{name}"));
                    let manifests = workspace(&dir, &settings, stable, added);
                    let lock = native_install(&dir, &store, registry, false);
                    (lock, manifests)
                };
                let (ancestor, _) = branch("ancestor", false, false);
                let (target, baseline) = branch("target", true, false);
                let (incoming, _) = branch("incoming", false, true);
                let (installed, manifests) = branch("installed", true, true);
                for (graph, expected) in [
                    (&target, "1.0.0"),
                    (&incoming, "2.0.0"),
                    (&installed, "2.0.0"),
                ] {
                    assert!(
                        graph.project().unwrap()["packages"]
                            .get(format!("host@{expected}"))
                            .is_some(),
                        "{format} native branch must contain host@{expected}"
                    );
                }
                let changes = [ManifestChange {
                    importer: "apps/feature",
                    before: baseline.get("apps/feature"),
                    after: manifests.get("apps/feature"),
                }];
                let options = ConvergeOptions {
                    configuration: Some(&config),
                    ..Default::default()
                };
                let converged = converge(&target, &installed, &changes, options).unwrap();
                let context = MergeContext {
                    target: MergeTarget::Ours,
                    manifests: &manifests,
                    configurations: [&config; 3],
                    configuration: &config,
                    patches: &BTreeMap::new(),
                    registry: None,
                };
                let merged = merge(&ancestor, &target, &incoming, Some(&context)).unwrap();
                for (name, out) in [("converge", &converged), ("merge", &merged)] {
                    let graph = out.project().unwrap();
                    assert!(
                        graph["packages"].get("host@2.0.0").is_none(),
                        "{format} dedupePeers={flat} {name} retained host@2: {}",
                        graph["snapshots"]
                    );
                    assert!(
                        graph["packages"].get("leaf@2.0.0").is_none(),
                        "{format} {name} retained the drifting provider's child"
                    );
                    let rendered = out.to_yaml(Default::default()).unwrap();
                    let roundtrip = Lockfile::parse(&rendered).unwrap();
                    assert!(roundtrip.documents_equal(out));
                    let fresh = root.join(format!("{format}-{flat}-{name}-fresh"));
                    workspace(&fresh, &settings, true, true);
                    fs::write(fresh.join("pnpm-lock.yaml"), &rendered).unwrap();
                    native_install(&fresh, &store, registry, true);
                    assert_eq!(
                        fs::read_to_string(fresh.join("pnpm-lock.yaml")).unwrap(),
                        rendered
                    );
                    let (suite, _) =
                        installed_package(&fresh.join("apps/feature/node_modules"), "suite");
                    for (consumer, version) in [("widget", "2.0.0"), ("addon", "1.0.0")] {
                        let (consumer, manifest) =
                            installed_package(suite.parent().unwrap(), consumer);
                        assert_eq!(manifest["version"], version);
                        let (host, manifest) =
                            installed_package(consumer.parent().unwrap(), "host");
                        assert_eq!(manifest["version"], "1.0.0");
                        let (_, manifest) = installed_package(host.parent().unwrap(), "leaf");
                        assert_eq!(manifest["version"], "1.0.0");
                        let (_, manifest) = installed_package(host.parent().unwrap(), "engine");
                        assert_eq!(manifest["version"], "3.0.0");
                    }
                }
                assert!(
                    converge(&target, &converged, &changes, options)
                        .unwrap()
                        .documents_equal(&converged)
                );
            }
        },
    );
}

#[test]
#[ignore = "requires PNPM_BIN and tar"]
fn disabling_auto_install_preserves_a_consumers_same_name_ordinary_dependency() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let store = root.join("store");
    with_registry(
        vec![
            json!({"name":"host","version":"1.0.0"}),
            json!({"name":"host","version":"2.0.0"}),
            json!({"name":"suite","version":"1.0.0","dependencies":{"host":"2.0.0"},"peerDependencies":{"host":"*"}}),
        ],
        root,
        |registry| {
            let settings = json!({"packages":["apps/*"],"registry":registry,"minimumReleaseAge":0,"autoInstallPeers":false});
            let prepare = |name, added| {
                let dir = root.join(name);
                let mut manifests = workspace(&dir, &settings, false, added);
                let stable = manifests.get_mut("apps/stable").unwrap();
                stable["dependencies"] = json!({"host":"1.0.0"});
                fs::write(dir.join("apps/stable/package.json"), stable.to_string()).unwrap();
                if pnpm_version().major() == 9 {
                    fs::write(dir.join(".npmrc"), "auto-install-peers=false\n").unwrap();
                }
                (dir, manifests)
            };
            let (base, before) = prepare("base", false);
            let target = native_install(&base, &store, registry, false);
            let (candidate, after) = prepare("candidate", true);
            let installed = native_install(&candidate, &store, registry, false);
            assert_eq!(
                installed.project().unwrap()["settings"]["autoInstallPeers"],
                false
            );
            let changes = [ManifestChange {
                importer: "apps/feature",
                before: before.get("apps/feature"),
                after: after.get("apps/feature"),
            }];
            let config = cfg(&settings);
            for configuration in [None, Some(&config)] {
                let output = converge(
                    &target,
                    &installed,
                    &changes,
                    ConvergeOptions {
                        configuration,
                        ..Default::default()
                    },
                )
                .unwrap();
                assert!(output.documents_equal(&installed));
            }
            let (suite, _) =
                installed_package(&candidate.join("apps/feature/node_modules"), "suite");
            let (_, host) = installed_package(suite.parent().unwrap(), "host");
            assert_eq!(host["version"], "2.0.0");
        },
    );
}

#[test]
#[ignore = "requires PNPM_BIN, node, and tar"]
fn required_peers_and_ordinary_dependencies_load_a_portable_release_after_frozen_install() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let store = root.join("store");
    let other_os = if cfg!(target_os = "linux") {
        "darwin"
    } else {
        "linux"
    };
    let ordinary = json!({"name":"widget","version":"3.0.0","dependencies":{"host":"^1"}});
    with_registry(
        vec![
            json!({"name":"host","version":"1.0.0","os":[other_os],"main":"package.json"}),
            json!({"name":"host","version":"1.1.0","main":"package.json"}),
            json!({"name":"widget","version":"1.0.0","peerDependencies":{"host":"1.0.0"}}),
            json!({"name":"widget","version":"2.0.0","peerDependencies":{"host":"*"}}),
            ordinary.clone(),
        ],
        root,
        |registry| {
            let settings = json!({"packages":["apps/*"],"registry":registry,"minimumReleaseAge":0,"dedupePeerDependents":false});
            let config = cfg(&settings);
            let prepare = |name: &str, version: Option<&str>| {
                let dir = root.join(name);
                let mut manifests = workspace(&dir, &settings, false, false);
                let stable = manifests.get_mut("apps/stable").unwrap();
                stable["optionalDependencies"] = json!({"widget":"1.0.0"});
                fs::write(dir.join("apps/stable/package.json"), stable.to_string()).unwrap();
                if let Some(version) = version {
                    let feature = manifests.get_mut("apps/feature").unwrap();
                    feature["dependencies"] = json!({"widget":version});
                    fs::write(dir.join("apps/feature/package.json"), feature.to_string()).unwrap();
                }
                if pnpm_version().major() == 9 {
                    fs::write(dir.join(".npmrc"), "dedupe-peer-dependents=false\n").unwrap();
                }
                (dir, manifests)
            };
            let (baseline, before) = prepare("baseline", None);
            let base = native_install(&baseline, &store, registry, false);
            assert_eq!(
                base.project().unwrap()["packages"]["host@1.0.0"]["os"],
                json!([other_os])
            );
            for version in ["2.0.0", "3.0.0"] {
                let (candidate, after) = prepare(&format!("candidate-{version}"), Some(version));
                let installed = native_install(&candidate, &store, registry, false);
                let mut metadata = RegistryMetadata::default();
                if version == "3.0.0" {
                    let mut manifest = ordinary.clone();
                    manifest["dist"] = json!({
                    "tarball":format!("{registry}/widget/-/widget-3.0.0.tgz"),
                    "integrity":installed.project().unwrap()["packages"]["widget@3.0.0"]["resolution"]["integrity"]});
                    metadata
                        .insert(
                            &RegistryRequest::Manifest {
                                name: "widget".into(),
                                version: version.into(),
                            },
                            manifest,
                            registry,
                            false,
                        )
                        .unwrap();
                }
                let change = ManifestChange {
                    importer: "apps/feature",
                    before: before.get("apps/feature"),
                    after: after.get("apps/feature"),
                };
                let out = converge(
                    &base,
                    &installed,
                    &[change],
                    ConvergeOptions {
                        configuration: Some(&config),
                        registry: Some(&metadata),
                        ..Default::default()
                    },
                )
                .unwrap();
                let (fresh, _) = prepare(&format!("fresh-{version}"), Some(version));
                fs::write(
                    fresh.join("pnpm-lock.yaml"),
                    out.to_yaml(Default::default()).unwrap(),
                )
                .unwrap();
                native_install(&fresh, &store, registry, true);
                for dir in [&candidate, &fresh] {
                    let load = std::process::Command::new("node").current_dir(dir).args(["-p",
                    "require('node:module').createRequire(require('node:fs').realpathSync('apps/feature/node_modules/widget/package.json'))('host').version"
                ]).output().unwrap();
                    assert!(
                        load.status.success(),
                        "{version}: {}",
                        String::from_utf8_lossy(&load.stderr)
                    );
                    assert_eq!(
                        String::from_utf8(load.stdout).unwrap().trim(),
                        "1.1.0",
                        "widget@{version} in {}",
                        dir.display()
                    );
                }
            }
        },
    );
}
