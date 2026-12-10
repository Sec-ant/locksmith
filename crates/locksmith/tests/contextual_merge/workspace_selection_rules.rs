use super::{cfg, lock};
use locksmith::{
    Lockfile, LockfileError, MergeContext, MergeTarget, Value, WorkspaceConfig, merge,
};
use serde_json::json;
use std::collections::BTreeMap;

#[test]
fn empty_workspace_rules_stay_absent_in_the_merged_lockfile() {
    let input = Lockfile::parse("lockfileVersion: '9.0'\nsettings:\n  autoInstallPeers: true\n  excludeLinksFromLockfile: false\nimporters:\n  .: {}\n").unwrap();
    let config = cfg(&json!({"overrides": {}, "patchedDependencies": {}}));
    let result = merge(
        &input,
        &input,
        &input,
        Some(&MergeContext {
            target: MergeTarget::Ours,
            manifests: &BTreeMap::from([(".".into(), json!({}))]),
            configurations: [&config; 3],
            configuration: &config,
            patches: &BTreeMap::new(),
            registry: None,
        }),
    )
    .unwrap();
    let project = result.project().unwrap();
    assert!(project.get("overrides").is_none());
    assert!(project.get("patchedDependencies").is_none());
}

#[test]
fn unmaterialized_releases_use_their_locked_peer_instances() {
    let mut data = lock(1, 1, false).project().unwrap().clone();
    data["importers"]["."]["dependencies"]["lib"]["version"] = json!("1.0.0");
    let input = Lockfile::parse(&data.to_string()).unwrap();
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{"a":"1.0.0","b":"1.0.0","lib":"1.0.0"}}),
    )]);
    let config = WorkspaceConfig::default();
    let output = merge(
        &input,
        &input,
        &input,
        Some(&MergeContext {
            target: MergeTarget::Ours,
            manifests: &manifests,
            configurations: [&config; 3],
            configuration: &config,
            patches: &BTreeMap::new(),
            registry: None,
        }),
    )
    .unwrap();
    output
        .validate(locksmith::ValidateOptions::default())
        .unwrap();
    assert_eq!(
        output.project().unwrap()["importers"]["."]["dependencies"]["lib"]["version"],
        "1.0.0(a@1.0.0)(b@1.0.0)"
    );

    data["packages"]["wrapper@1.0.0"] = json!({"resolution":{"integrity":"sha512-wrapper"}});
    data["snapshots"]["wrapper@1.0.0"] = json!({"dependencies":{"lib":"1.0.0"}});
    data["importers"]["."]["dependencies"]
        .as_object_mut()
        .unwrap()
        .remove("lib");
    data["importers"]["."]["dependencies"]["wrapper"] =
        json!({"specifier":"1.0.0","version":"1.0.0"});
    let nested = Lockfile::parse(&data.to_string()).unwrap();
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{"a":"1.0.0","b":"1.0.0","wrapper":"1.0.0"}}),
    )]);
    let output = merge(
        &nested,
        &nested,
        &nested,
        Some(&MergeContext {
            target: MergeTarget::Ours,
            manifests: &manifests,
            configurations: [&config; 3],
            configuration: &config,
            patches: &BTreeMap::new(),
            registry: None,
        }),
    )
    .unwrap();
    output
        .validate(locksmith::ValidateOptions::default())
        .unwrap();
    assert_eq!(
        output.project().unwrap()["snapshots"]["wrapper@1.0.0(a@1.0.0)(b@1.0.0)"]["dependencies"]["lib"],
        "1.0.0(a@1.0.0)(b@1.0.0)"
    );
}

#[test]
fn final_manifest_and_target_preference_resolve_competing_pins_and_peer_cycles() {
    for cycle in [false, true] {
        let base = lock(1, 1, cycle);
        let ours = lock(2, 2, cycle);
        let theirs = lock(3, 1, cycle);
        let manifests = BTreeMap::from([(
            ".".into(),
            json!({"dependencies":{"a":"*","b":"2.0.0","lib":"1.0.0"}}),
        )]);
        let config = json!({});
        let patches = BTreeMap::new();
        let normalized_config = cfg(&config);
        let context = MergeContext {
            target: MergeTarget::Theirs,
            manifests: &manifests,
            configurations: [&normalized_config; 3],
            configuration: &normalized_config,
            patches: &patches,
            registry: None,
        };
        let result = merge(&base, &ours, &theirs, Some(&context)).unwrap();
        result
            .validate(locksmith::ValidateOptions::default())
            .unwrap();
        let swapped = MergeContext {
            target: MergeTarget::Ours,
            registry: None,
            ..context
        };
        assert_eq!(
            merge(&base, &theirs, &ours, Some(&swapped))
                .unwrap()
                .project(),
            result.project()
        );
        assert_eq!(
            merge(&result, &result, &result, Some(&swapped))
                .unwrap()
                .project(),
            result.project()
        );
        let doc = result.project().unwrap();
        assert_eq!(
            doc["importers"]["."]["dependencies"]["a"]["version"],
            "3.0.0"
        );
        assert_eq!(
            doc["importers"]["."]["dependencies"]["b"]["version"],
            "2.0.0"
        );
        assert_eq!(
            doc["importers"]["."]["dependencies"]["lib"]["version"],
            "1.0.0(a@3.0.0)(b@2.0.0)"
        );
        if cycle {
            assert_eq!(
                doc["snapshots"]["wrapper@1.0.0(a@3.0.0)(b@2.0.0)"]["dependencies"]["lib"],
                "1.0.0(a@3.0.0)(b@2.0.0)"
            );
        }
        assert_eq!(
            Lockfile::parse(&result.to_yaml(locksmith::FormatOptions::default()).unwrap())
                .unwrap()
                .project(),
            result.project()
        );
    }
}

#[test]
fn unavailable_versions_are_reported_with_the_affected_dependency() {
    let base = lock(1, 1, false);
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"a":"4.0.0"}}))]);
    let config = json!({});
    let patches = BTreeMap::new();
    let normalized_config = cfg(&config);
    let context = MergeContext {
        target: MergeTarget::Theirs,
        manifests: &manifests,
        configurations: [&normalized_config; 3],
        configuration: &normalized_config,
        patches: &patches,
        registry: None,
    };
    assert!(
        matches!(merge(&base,&base,&base,Some(&context)),Err(LockfileError::ResolutionRequired {path,..}) if path==["importers",".","dependencies","a"])
    );
}

#[test]
fn same_snapshot_regular_dependency_disagreement_uses_the_target_graph() {
    let make = |runtime: u8| {
        let mut data: Value = lock(1, 1, false).project().unwrap().clone();
        data["packages"][format!("runtime@{runtime}.0.0")] =
            json!({"resolution":{"integrity":"sha512-runtime"}});
        data["snapshots"][format!("runtime@{runtime}.0.0")] = json!({});
        data["snapshots"]["lib@1.0.0(a@1.0.0)(b@1.0.0)"]["dependencies"]["runtime"] =
            json!(format!("{runtime}.0.0"));
        Lockfile::parse(&data.to_string()).unwrap()
    };
    let base = make(1);
    let ours = make(2);
    let theirs = make(3);
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{"a":"*","b":"*","lib":"1.0.0"}}),
    )]);
    let config = json!({});
    let patches = BTreeMap::new();
    let normalized_config = cfg(&config);
    let context = MergeContext {
        target: MergeTarget::Theirs,
        manifests: &manifests,
        configurations: [&normalized_config; 3],
        configuration: &normalized_config,
        patches: &patches,
        registry: None,
    };
    let result = merge(&base, &ours, &theirs, Some(&context)).unwrap();
    assert_eq!(
        result.project().unwrap()["snapshots"]["lib@1.0.0(a@1.0.0)(b@1.0.0)"]["dependencies"]["runtime"],
        "3.0.0"
    );
}

#[test]
fn changed_resolution_configuration_uses_an_input_with_that_configuration() {
    let input = lock(1, 1, false);
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"a":"1.0.0"}}))]);
    let before = json!({});
    let after = json!({"packageExtensions":{"a":{"dependencies":{"extra":"*"}}}});
    let patches = BTreeMap::new();
    assert!(matches!(
        merge(
            &input,
            &input,
            &input,
            Some(&MergeContext {
                target: MergeTarget::Theirs,
                manifests: &manifests,
                configurations: [&cfg(&before); 3],
                configuration: &cfg(&after),
                patches: &patches,
                registry: None,
            })
        ),
        Err(LockfileError::ResolutionRequired { .. })
    ));
}

#[test]
fn mainline_pins_survive_unrelated_configuration_edits_until_the_branch_requires_a_change() {
    let mainline = lock(1, 1, false);
    let topic = lock(2, 1, false);
    let before = WorkspaceConfig::default();
    let after = cfg(&json!({"packageExtensions":{"unrelated":{"dependencies":{"extra":"1.0.0"}}}}));
    for (required, expected) in [("*", "1.0.0"), ("^2", "2.0.0")] {
        let manifests = BTreeMap::from([(
            ".".into(),
            json!({"dependencies":{"a":required,"b":"*","lib":"1.0.0"}}),
        )]);
        let result = merge(
            &mainline,
            &topic,
            &mainline,
            Some(&MergeContext {
                target: MergeTarget::Theirs,
                manifests: &manifests,
                configurations: [&before, &after, &before],
                configuration: &after,
                patches: &BTreeMap::new(),
                registry: None,
            }),
        )
        .unwrap();
        let pins = &result.project().unwrap()["importers"]["."]["dependencies"];
        assert_eq!(pins["a"]["version"], expected);
        assert_eq!(
            pins["lib"]["version"],
            format!("1.0.0(a@{expected})(b@1.0.0)")
        );
    }
}

#[test]
fn matching_configuration_candidates_precede_other_configurations_direct_pins() {
    let base = lock(1, 1, false);
    let mut ours = lock(3, 1, false).project().unwrap().clone();
    let opaque = "lib@1.0.0(ffffffffffffffffffffffffffffffff)";
    let body = ours["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("lib@1.0.0(a@3.0.0)(b@1.0.0)")
        .unwrap();
    ours["snapshots"][opaque] = body;
    ours["importers"]["."]["dependencies"]["lib"]["version"] =
        json!("1.0.0(ffffffffffffffffffffffffffffffff)");
    let ours = Lockfile::parse(&ours.to_string()).unwrap();
    let mut theirs = lock(2, 1, false).project().unwrap().clone();
    let dependency = theirs["importers"]["."]["dependencies"]
        .as_object_mut()
        .unwrap()
        .remove("lib")
        .unwrap();
    theirs["importers"]["other"] = json!({"dependencies":{"lib":dependency}});
    theirs["packageExtensionsChecksum"] = json!("sha256-final");
    let theirs = Lockfile::parse(&theirs.to_string()).unwrap();
    let before = WorkspaceConfig::default();
    let after = cfg(&json!({"packageExtensions":{"unrelated":{"dependencies":{"extra":"1.0.0"}}}}));
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{"a":"2.0.0","b":"1.0.0","lib":"1.0.0"}}),
    )]);
    let patches = BTreeMap::new();
    let result = merge(
        &base,
        &ours,
        &theirs,
        Some(&MergeContext {
            target: MergeTarget::Theirs,
            manifests: &manifests,
            configurations: [&before, &before, &after],
            configuration: &after,
            patches: &patches,
            registry: None,
        }),
    )
    .unwrap();
    result
        .validate(locksmith::ValidateOptions::default())
        .unwrap();
    assert_eq!(
        result.project().unwrap()["importers"]["."]["dependencies"]["lib"]["version"],
        "1.0.0(a@2.0.0)(b@1.0.0)"
    );
}

#[test]
fn workspace_sources_and_peer_overrides_follow_the_effective_manifest() {
    let input = Lockfile::parse("lockfileVersion: '9.0'\nimporters: {'.': {}}").unwrap();
    let manifests = BTreeMap::from([
        (".".into(), json!({})),
        (
            "tools/tsconfig".into(),
            json!({"name":"tsconfig","version":"0.0.0"}),
        ),
        ("lib".into(), json!({"name":"lib","version":"1.2.0"})),
        (
            "app".into(),
            json!({
                "dependencies":{"tsconfig":"workspace:","local":"npm:lib@^1"},
                "devDependencies":{"lib":"workspace:^"},
                "peerDependencies":{"lib":"workspace:^","lint":"catalog:"}
            }),
        ),
    ]);
    let config = cfg(
        &json!({"autoInstallPeers":false,"linkWorkspacePackages":true,"overrides":{"lib":"link:lib"},"patchedDependencies":null}),
    );
    let result = merge(
        &input,
        &input,
        &input,
        Some(&MergeContext {
            target: MergeTarget::Ours,
            manifests: &manifests,
            configurations: [&config; 3],
            configuration: &config,
            patches: &BTreeMap::new(),
            registry: None,
        }),
    )
    .unwrap();
    assert_eq!(
        result.project().unwrap()["importers"]["app"],
        json!({"dependencies":{
            "tsconfig":{"specifier":"workspace:","version":"link:../tools/tsconfig"},
            "local":{"specifier":"npm:lib@^1","version":"link:../lib"},
            "lib":{"specifier":"link:../lib","version":"link:../lib"}
        }})
    );
}

#[test]
fn direct_aliases_keep_bare_version_pins_and_prune_stale_publication_times() {
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"a":"npm:a@1.0.0"}}))]);
    let config = WorkspaceConfig::default();
    for prefix in ["", "/"] {
        let mut data = lock(1, 1, false).project().unwrap().clone();
        let kept = format!("{prefix}a@1.0.0");
        let stale = format!("{prefix}b@1.0.0");
        data["time"] = json!({&kept:"2026-01-01T00:00:00.000Z",stale:"2026-02-01T00:00:00.000Z"});
        let input = Lockfile::parse(&data.to_string()).unwrap();
        let result = merge(
            &input,
            &input,
            &input,
            Some(&MergeContext {
                target: MergeTarget::Ours,
                manifests: &manifests,
                configurations: [&config; 3],
                configuration: &config,
                patches: &BTreeMap::new(),
                registry: None,
            }),
        )
        .unwrap();
        let data = result.project().unwrap();
        assert_eq!(
            data["importers"]["."]["dependencies"]["a"]["version"],
            "1.0.0"
        );
        assert_eq!(data["time"], json!({kept:"2026-01-01T00:00:00.000Z"}));
    }
}

#[test]
fn numeric_npm_aliases_follow_the_runner_for_direct_and_catalog_pins() {
    for (runner, target, pin) in [("10.34.9", "1", "1@1.2.0"), ("11.1.0", "foo", "1.2.0")] {
        let runner = runner.parse().unwrap();
        for catalog in [false, true] {
            let make = |specifier: &str, actual: &str, pin: &str| {
                let authored = if catalog { "catalog:" } else { specifier };
                let key = format!("{actual}@1.2.0");
                let mut project = json!({"lockfileVersion":"9.0",
                    "importers":{".":{"dependencies":{"foo":{"specifier":authored,"version":pin}}}},
                    "packages":{&key:{"resolution":{}}},"snapshots":{&key:{}}});
                let mut raw = json!({});
                if catalog {
                    project["catalogs"] =
                        json!({"default":{"foo":{"specifier":specifier,"version":"1.2.0"}}});
                    raw["catalog"] = json!({"foo":specifier});
                }
                (
                    Lockfile::parse(&project.to_string()).unwrap(),
                    WorkspaceConfig::from_pnpm_version(&raw, &runner).unwrap(),
                )
            };
            let (base, before) = make("^1", "foo", "1.2.0");
            let (other, after) = make("npm:1", target, pin);
            let authored = if catalog { "catalog:" } else { "npm:1" };
            let manifests =
                BTreeMap::from([(".".into(), json!({"dependencies":{"foo":authored}}))]);
            let merged = merge(
                &base,
                &base,
                &other,
                Some(&MergeContext {
                    target: MergeTarget::Ours,
                    manifests: &manifests,
                    configurations: [&before, &before, &after],
                    configuration: &after,
                    patches: &BTreeMap::new(),
                    registry: None,
                }),
            )
            .unwrap();
            assert_eq!(
                merged.project().unwrap()["importers"]["."]["dependencies"]["foo"]["version"],
                pin
            );
        }
    }
}

#[test]
fn root_importer_peers_apply_to_importers_sorting_before_dot() {
    let make = |peer_version: &str, lib_pin: &str| {
        let mut doc = json!({
            "lockfileVersion": "9.0",
            "importers": {
                "!app": {"dependencies": {"lib": {"specifier": "1.0.0", "version": lib_pin}}},
                ".": {"dependencies": {"peer": {"specifier": peer_version, "version": peer_version}}}
            },
            "packages": {
                "lib@1.0.0": {"resolution": {"integrity": "sha512-lib"}, "peerDependencies": {"peer": "^1 || ^2"}},
                format!("peer@{peer_version}"): {"resolution": {"integrity": "sha512-peer"}}
            },
            "snapshots": {
                format!("lib@1.0.0(peer@{peer_version})"): {"dependencies": {"peer": peer_version}},
                format!("peer@{peer_version}"): {}
            }
        });
        doc["importers"]
            .as_object_mut()
            .unwrap()
            .get_mut("!app")
            .unwrap()["dependencies"]["lib"]["version"] = json!(lib_pin);
        Lockfile::parse(&doc.to_string()).unwrap()
    };
    let base = make("1.0.0", "1.0.0(peer@1.0.0)");
    let ours = make("2.0.0", "1.0.0(peer@2.0.0)");

    let manifests = BTreeMap::from([
        ("!app".into(), json!({"dependencies": {"lib": "1.0.0"}})),
        (".".into(), json!({"dependencies": {"peer": "2.0.0"}})),
    ]);
    let config = WorkspaceConfig::default();
    let merged = merge(
        &base,
        &ours,
        &base,
        Some(&MergeContext {
            target: MergeTarget::Theirs,
            manifests: &manifests,
            configurations: [&config; 3],
            configuration: &config,
            patches: &BTreeMap::new(),
            registry: None,
        }),
    )
    .unwrap();
    let doc = merged.project().unwrap();
    assert_eq!(
        doc["importers"]["!app"]["dependencies"]["lib"]["version"],
        "1.0.0(peer@2.0.0)"
    );
    let keys: Vec<_> = doc["importers"].as_object().unwrap().keys().collect();
    assert_eq!(keys, ["!app", "."]);
}

#[test]
fn peer_instances_sharing_a_package_require_a_single_artifact() {
    let first = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    let second = "sha256-ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0=";
    let url = "https://registry.example/tool.tgz";
    let key = format!("tool@{url}");
    let empty = json!({"lockfileVersion":"9.0","importers":{".":{}}});
    let base = Lockfile::parse(&empty.to_string()).unwrap();
    let branch = |id: &str, version: &str, digest: &str| {
        let mut doc = empty.clone();
        doc["catalogs"] = json!({"default":{"tool":{"specifier":url,"version":"1.0.0"}}});
        doc["importers"][id]["dependencies"] = json!({"tool":{"specifier":"catalog:","version":format!("{url}(host@{version})")},"host":{"specifier":version,"version":version}});
        doc["packages"] = json!({&key:{"version":"1.0.0","resolution":{"tarball":url,"integrity":digest},"peerDependencies":{"host":"*"}},format!("host@{version}"):{"resolution":{}}});
        doc["snapshots"] = json!({format!("{key}(host@{version})"):{"dependencies":{"host":version}},format!("host@{version}"):{}});
        if digest == second {
            doc["snapshots"][format!("{key}(host@{version})")]["dependencies"]["extra"] =
                json!("1.0.0");
            doc["packages"]["extra@1.0.0"] = json!({"resolution":{}});
            doc["snapshots"]["extra@1.0.0"] = json!({});
        }
        Lockfile::parse(&doc.to_string()).unwrap()
    };
    let manifests = BTreeMap::from([
        (".".into(), json!({})),
        (
            "a".into(),
            json!({"dependencies":{"tool":"catalog:","host":"1.0.0"}}),
        ),
        (
            "b".into(),
            json!({"dependencies":{"tool":"catalog:","host":"2.0.0"}}),
        ),
    ]);
    let config = cfg(&json!({"catalog":{"tool":url}}));
    let ours = branch("a", "1.0.0", first);
    for target in [MergeTarget::Ours, MergeTarget::Theirs] {
        let ctx = MergeContext {
            target,
            manifests: &manifests,
            configurations: [&config; 3],
            configuration: &config,
            patches: &BTreeMap::new(),
            registry: None,
        };
        for (digest, agrees) in [(first, true), (second, false)] {
            let result = merge(&base, &ours, &branch("b", "2.0.0", digest), Some(&ctx));
            if agrees {
                let lock = result.unwrap();
                for version in ["1.0.0", "2.0.0"] {
                    assert_eq!(
                        lock.project().unwrap()["snapshots"][format!("{key}(host@{version})")]["dependencies"]
                            ["host"],
                        version
                    );
                }
            } else {
                assert!(
                    matches!(result,Err(LockfileError::ResolutionRequired{path,..}) if path == ["packages",&key,"resolution"])
                );
            }
        }
    }
}

#[test]
fn peer_instances_keep_the_recorded_registry_tarball_for_the_same_release() {
    let empty = json!({"lockfileVersion":"9.0","importers":{".":{}}});
    let base = Lockfile::parse(&empty.to_string()).unwrap();
    let digest = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    let tarball = "https://registry.example/npm/@scope/tool/-/tool-1.0.0.tgz";
    let branch = |id: &str, host: &str, resolution: Value| {
        let mut doc = empty.clone();
        let tool = format!("@scope/tool@1.0.0(host@{host})");
        doc["importers"][id]["dependencies"] = json!({
            "@scope/tool":{"specifier":"1.0.0","version":format!("1.0.0(host@{host})")},
            "host":{"specifier":host,"version":host}
        });
        doc["packages"] = json!({"@scope/tool@1.0.0":{"resolution":resolution,"peerDependencies":{"host":"*"}},format!("host@{host}"):{"resolution":{}}});
        doc["snapshots"] = json!({tool:{"dependencies":{"host":host}},format!("host@{host}"):{}});
        Lockfile::parse(&doc.to_string()).unwrap()
    };
    let manifests = BTreeMap::from([
        (".".into(), json!({})),
        (
            "a".into(),
            json!({"dependencies":{"@scope/tool":"1.0.0","host":"1.0.0"}}),
        ),
        (
            "b".into(),
            json!({"dependencies":{"@scope/tool":"1.0.0","host":"2.0.0"}}),
        ),
    ]);
    let config = WorkspaceConfig::default();
    let ctx = MergeContext {
        target: MergeTarget::Ours,
        manifests: &manifests,
        configuration: &config,
        configurations: [&config; 3],
        patches: &BTreeMap::new(),
        registry: None,
    };
    let implicit = json!({"integrity":digest});
    let explicit = json!({"integrity":digest,"tarball":tarball});
    for (a, b) in [(&implicit, &explicit), (&explicit, &implicit)] {
        let lock = merge(
            &base,
            &branch("a", "1.0.0", a.clone()),
            &branch("b", "2.0.0", b.clone()),
            Some(&ctx),
        )
        .unwrap();
        assert_eq!(
            lock.project().unwrap()["packages"]["@scope/tool@1.0.0"]["resolution"],
            explicit
        );
    }
    for (a, b) in [
        (
            implicit.clone(),
            json!({"integrity":digest,"tarball":"https://registry.example/unrelated.tgz"}),
        ),
        (
            implicit,
            json!({"integrity":"sha256-ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0=","tarball":tarball}),
        ),
        (
            explicit,
            json!({"integrity":digest,"tarball":"https://mirror.example/@scope/tool/-/tool-1.0.0.tgz"}),
        ),
        (json!({}), json!({"tarball":tarball})),
    ] {
        let result = merge(
            &base,
            &branch("a", "1.0.0", a),
            &branch("b", "2.0.0", b),
            Some(&ctx),
        );
        assert!(
            matches!(result, Err(LockfileError::ResolutionRequired { path, .. })
                if path == ["packages", "@scope/tool@1.0.0", "resolution"])
        );
    }
}

#[test]
fn hook_headers_and_package_edges_need_a_source_witnessing_the_configured_hook() {
    let manifest = json!({"dependencies":{"parent":"1.0.0"}});
    let make = |checksum: Option<&str>, child: &str| {
        let mut doc = json!({
            "lockfileVersion":"9.0", "settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
            "importers":{".":{"dependencies":{"parent":{"specifier":"1.0.0","version":"1.0.0"}}}},
            "packages":{"parent@1.0.0":{"resolution":{"integrity":"sha512-parent"}},
                        format!("child@{child}"):{"resolution":{"integrity":format!("sha512-{child}")}}},
            "snapshots":{"parent@1.0.0":{"dependencies":{"child":child}}, format!("child@{child}"):{}}
        });
        if let Some(hash) = checksum {
            doc["pnpmfileChecksum"] = json!(hash);
        }
        Lockfile::parse(&doc.to_string()).unwrap()
    };
    for active in [false, true] {
        let expected = active.then_some("verified-target-checksum");
        let config = if active {
            cfg(&json!({"pnpmfileChecksum":expected}))
        } else {
            cfg(&json!({}))
        };
        let stale = make(Some("obsolete-checksum"), "2.0.0");
        let valid = make(expected, "1.0.0");
        let context = MergeContext {
            target: MergeTarget::Ours,
            manifests: &BTreeMap::from([(".".into(), manifest.clone())]),
            configurations: [&config; 3],
            configuration: &config,
            patches: &BTreeMap::new(),
            registry: None,
        };
        let result = merge(&valid, &stale, &valid, Some(&context)).unwrap();
        let doc = result.project().unwrap();
        assert_eq!(doc["pnpmfileChecksum"].as_str(), expected);
        assert_eq!(
            doc["snapshots"]["parent@1.0.0"]["dependencies"]["child"],
            "1.0.0"
        );
        assert!(merge(&stale, &stale, &stale, Some(&context)).is_err());
    }
}

#[test]
fn unknown_runner_numeric_catalog_merge_preserves_observed_alias_target() {
    let make = |specifier: &str, target: &str, version: &str, reference: &str| {
        let key = format!("{target}@{version}");
        let project = json!({"lockfileVersion":"9.0",
            "catalogs":{"default":{"tool":{"specifier":specifier,"version":version}}},
            "importers":{".":{"dependencies":{"tool":{"specifier":"catalog:","version":reference}}}},
            "packages":{&key:{"resolution":{}}},"snapshots":{&key:{}}});
        (
            Lockfile::parse(&project.to_string()).unwrap(),
            cfg(&json!({"catalog":{"tool":specifier}})),
        )
    };
    let (base, before) = make("^1", "tool", "1.2.0", "1.2.0");
    let (installed, after) = make("npm:1", "1", "2.0.0", "1@2.0.0");
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"tool":"catalog:"}}))]);
    installed.validate(Default::default()).unwrap();
    let merged = merge(
        &base,
        &base,
        &installed,
        Some(&MergeContext {
            target: MergeTarget::Ours,
            manifests: &manifests,
            configurations: [&before, &before, &after],
            configuration: &after,
            patches: &BTreeMap::new(),
            registry: None,
        }),
    )
    .unwrap();
    assert_eq!(
        merged.project().unwrap()["catalogs"],
        installed.project().unwrap()["catalogs"]
    );
    assert_eq!(
        merged.project().unwrap()["importers"],
        installed.project().unwrap()["importers"]
    );
}
