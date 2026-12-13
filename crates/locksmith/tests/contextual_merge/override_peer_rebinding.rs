use super::{cfg, lock};
use locksmith::{Lockfile, MergeContext, MergeTarget, PeerRules, Value, inspect_peers, merge};
use serde_json::json;
use std::collections::BTreeMap;

#[test]
fn changed_peer_overrides_rebuild_declarations_and_instances() {
    use sha2::{Digest, Sha256};
    for (explicit_provider, opaque) in [(false, false), (true, false), (false, true), (true, true)]
    {
        let make = |release: u8, provider: u8| {
            let suffix = if opaque {
                "(ffffffffffffffffffffffffffffffff)".to_owned()
            } else {
                format!("(a@{provider}.0.0)")
            };
            let mut data = json!({
                "lockfileVersion":"9.0",
                "settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
                "overrides":{"lib>a":format!("{provider}.0.0")},
                "importers":{".":{"dependencies":{"lib":{"specifier":format!("{release}.0.0"),"version":format!("{release}.0.0{suffix}")}}}},
                "packages":{
                    format!("lib@{release}.0.0"):{"resolution":{"integrity":"sha512-lib"},"peerDependencies":{"a":format!("{provider}.0.0")}},
                    "a@1.0.0":{"resolution":{"integrity":"sha512-a1"}},
                    "a@2.0.0":{"resolution":{"integrity":"sha512-a2"}}
                },
                "snapshots":{
                    format!("lib@{release}.0.0{suffix}"):{"dependencies":{"a":format!("{provider}.0.0")}},
                    "a@1.0.0":{},"a@2.0.0":{}
                }
            });
            if explicit_provider {
                data["importers"]["."]["dependencies"]["a"] =
                    json!({"specifier":"1.0.0","version":"1.0.0"});
            }
            Lockfile::parse(&data.to_string()).unwrap()
        };
        let before = cfg(&json!({"overrides":{"lib>a":"1.0.0"}}));
        let after = cfg(&json!({"overrides":{"lib>a":"2.0.0"}}));
        let mut manifest = json!({"dependencies":{"lib":"2.0.0"}});
        if explicit_provider {
            manifest["dependencies"]["a"] = json!("1.0.0");
        }
        let manifests = BTreeMap::from([(".".into(), manifest)]);
        let result = merge(
            &make(1, 1),
            &make(1, 2),
            &make(2, 1),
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
        let provider = if explicit_provider { 1 } else { 2 };
        let reference = if opaque {
            let hash: String = Sha256::digest(format!("a@{provider}.0.0").as_bytes())[..16]
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect();
            format!("2.0.0({hash})")
        } else {
            format!("2.0.0(a@{provider}.0.0)")
        };
        let data = result.project().unwrap();
        assert_eq!(
            data["packages"]["lib@2.0.0"]["peerDependencies"]["a"],
            "2.0.0"
        );
        assert_eq!(
            data["importers"]["."]["dependencies"]["lib"]["version"],
            reference
        );
        assert_eq!(
            data["snapshots"][format!("lib@{reference}")]["dependencies"]["a"],
            format!("{provider}.0.0")
        );
        result
            .validate(locksmith::ValidateOptions::default())
            .unwrap();
    }
}

#[test]
fn transitive_override_rebinds_sibling_peer_consumers() {
    let make = |a: u8, include_parent: bool| {
        let mut data = lock(a, 1, false).project().unwrap().clone();
        if include_parent {
            data["packages"]["parent@1.0.0"] = json!({"resolution":{"integrity":"sha512-parent"}});
            data["snapshots"]["parent@1.0.0"] = json!({"dependencies":{"a":format!("{a}.0.0"),"b":"1.0.0","lib":format!("1.0.0(a@{a}.0.0)(b@1.0.0)")}});
            data["importers"]["."] =
                json!({"dependencies":{"parent":{"specifier":"1.0.0","version":"1.0.0"}}});
        }
        Lockfile::parse(&data.to_string()).unwrap()
    };
    let base = make(1, true);
    let ours = make(2, false);
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"parent":"1.0.0"}}))]);
    let before = json!({});
    let after = json!({"overrides":{"parent@1>a":"2.0.0"}});
    let patches = BTreeMap::new();
    let output = merge(
        &base,
        &ours,
        &base,
        Some(&MergeContext {
            target: MergeTarget::Theirs,
            manifests: &manifests,
            configurations: [&cfg(&before); 3],
            configuration: &cfg(&after),
            patches: &patches,
            registry: None,
        }),
    )
    .unwrap();
    let parent = &output.project().unwrap()["snapshots"]["parent@1.0.0"]["dependencies"];
    assert_eq!(parent["a"], "2.0.0");
    assert_eq!(parent["lib"], "1.0.0(a@2.0.0)(b@1.0.0)");
    output
        .validate(locksmith::ValidateOptions::default())
        .unwrap();
}

#[test]
fn override_upgrades_reuse_parent_instances_with_new_transitive_peers() {
    let make = |provider: u8, upgraded: bool| {
        let suffix = if upgraded {
            format!("(a@{provider}.0.0)")
        } else {
            String::new()
        };
        let runtime = if upgraded { "2.0.0" } else { "1.0.0" };
        let mut data = json!({
            "lockfileVersion":"9.0",
            "settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
            "overrides":{"runtime":runtime},
            "importers":{".":{"dependencies":{
                "a":{"specifier":"*","version":format!("{provider}.0.0")},
                "lib":{"specifier":"1.0.0","version":format!("1.0.0{suffix}")},
                "local":{"specifier":"link:local","version":"link:local"}
            }}},
            "packages":{
                format!("a@{provider}.0.0"):{"resolution":{"integrity":"sha512-a"}},
                "lib@1.0.0":{"resolution":{"integrity":"sha512-lib"}},
                "stable@1.0.0":{"resolution":{"integrity":"sha512-stable"}},
                format!("runtime@{runtime}"):{"resolution":{"integrity":"sha512-runtime"}}
            },
            "snapshots":{
                format!("a@{provider}.0.0"): {}, "stable@1.0.0":{},
                format!("lib@1.0.0{suffix}"):{"dependencies":{"runtime":format!("{runtime}{suffix}"),"stable":"1.0.0"}},
                format!("runtime@{runtime}{suffix}"):{}
            }
        });
        if upgraded {
            data["packages"]["runtime@2.0.0"]["peerDependencies"] = json!({"a":"*"});
            data["snapshots"][format!("runtime@2.0.0{suffix}")]["dependencies"] =
                json!({"a":format!("{provider}.0.0")});
            data["snapshots"][format!("lib@1.0.0{suffix}")]["transitivePeerDependencies"] =
                json!(["a"]);
        }
        Lockfile::parse(&data.to_string()).unwrap()
    };
    let base = make(1, false);
    let ours = make(1, true);
    let theirs = make(2, false);
    let before = cfg(&json!({"overrides":{"runtime":"1.0.0"}}));
    let after = cfg(&json!({"overrides":{"runtime":"2.0.0"}}));
    let final_config = cfg(&json!({"overrides":{"runtime":"2.0.0","unrelated":"3.0.0"}}));
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{"a":"*","lib":"1.0.0","local":"link:local"}}),
    )]);
    let patches = BTreeMap::new();
    let context = MergeContext {
        target: MergeTarget::Theirs,
        manifests: &manifests,
        configurations: [&before, &after, &before],
        configuration: &final_config,
        patches: &patches,
        registry: None,
    };
    let result = merge(&base, &ours, &theirs, Some(&context)).unwrap();
    let data = result.project().unwrap();
    assert_eq!(
        data["importers"]["."]["dependencies"]["lib"]["version"],
        "1.0.0(a@2.0.0)"
    );
    // The configured registry witness changes peer context while the local
    // sibling remains a link, never a candidate snapshot identity.
    assert_eq!(
        data["importers"]["."]["dependencies"]["local"],
        json!({"specifier":"link:local","version":"link:local"})
    );
    assert_eq!(
        data["snapshots"]["lib@1.0.0(a@2.0.0)"]["dependencies"],
        json!({"runtime":"2.0.0(a@2.0.0)","stable":"1.0.0"})
    );
    assert_eq!(
        data["snapshots"]["lib@1.0.0(a@2.0.0)"]["transitivePeerDependencies"],
        json!(["a"])
    );
    assert_eq!(
        data["snapshots"]["runtime@2.0.0(a@2.0.0)"]["dependencies"]["a"],
        "2.0.0"
    );
    result
        .validate(locksmith::ValidateOptions::default())
        .unwrap();

    // A matching version alone does not prove the same artifact or authorize
    // an unrelated transitive upgrade from the witness branch.
    for changed_artifact in [true, false] {
        let mut changed = ours.project().unwrap().clone();
        if changed_artifact {
            changed["packages"]["lib@1.0.0"]["resolution"]["integrity"] = json!("sha512-other");
        } else {
            changed["packages"]["stable@2.0.0"] =
                json!({"resolution":{"integrity":"sha512-stable-two"}});
            changed["snapshots"]["stable@2.0.0"] = json!({});
            changed["snapshots"]["lib@1.0.0(a@1.0.0)"]["dependencies"]["stable"] = json!("2.0.0");
        }
        let changed = Lockfile::parse(&changed.to_string()).unwrap();
        let result = merge(&base, &changed, &theirs, Some(&context)).unwrap();
        let data = result.project().unwrap();
        assert_eq!(
            data["packages"]["lib@1.0.0"],
            theirs.project().unwrap()["packages"]["lib@1.0.0"]
        );
        assert_eq!(
            data["snapshots"]["lib@1.0.0(a@2.0.0)"]["dependencies"],
            json!({"runtime":"2.0.0(a@2.0.0)","stable":"1.0.0"})
        );
    }
}

#[test]
fn new_override_peers_propagate_through_new_parent_releases_and_cycles() {
    for cycle in [false, true] {
        let make = |release: u8, provider: u8, upgraded: bool| {
            let suffix = if upgraded {
                format!("(a@{provider}.0.0)")
            } else {
                String::new()
            };
            let runtime = if upgraded { "2.0.0" } else { "1.0.0" };
            let mut data = json!({
                "lockfileVersion":"9.0",
                "settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
                "overrides":{"runtime":runtime},
                "importers":{".":{"dependencies":{
                    "a":{"specifier":"*","version":format!("{provider}.0.0")},
                    "wrapper":{"specifier":format!("{release}.0.0"),"version":format!("{release}.0.0{suffix}")}
                }}},
                "packages":{
                    format!("a@{provider}.0.0"):{"resolution":{"integrity":format!("sha512-a-{provider}")}},
                    format!("wrapper@{release}.0.0"):{"resolution":{"integrity":format!("sha512-wrapper-{release}")}},
                    format!("lib@{release}.0.0"):{"resolution":{"integrity":format!("sha512-lib-{release}")}},
                    format!("runtime@{runtime}"):{"resolution":{"integrity":format!("sha512-runtime-{runtime}")}}
                },
                "snapshots":{
                    format!("a@{provider}.0.0"): {},
                    format!("wrapper@{release}.0.0{suffix}"):{"dependencies":{"lib":format!("{release}.0.0{suffix}")}},
                    format!("lib@{release}.0.0{suffix}"):{"dependencies":{"runtime":format!("{runtime}{suffix}")}},
                    format!("runtime@{runtime}{suffix}"):{}
                }
            });
            if cycle {
                data["snapshots"][format!("lib@{release}.0.0{suffix}")]["dependencies"]["wrapper"] =
                    json!(format!("{release}.0.0{suffix}"));
            }
            for provider in [1, 3] {
                data["packages"][format!("a@{provider}.0.0")] =
                    json!({"resolution":{"integrity":format!("sha512-a-{provider}")}});
                data["snapshots"][format!("a@{provider}.0.0")] = json!({});
            }
            if release == 2 {
                for (id, provider) in [("packages/left", 1), ("packages/right", 3)] {
                    data["importers"][id] = json!({"dependencies":{
                        "a":{"specifier":format!("{provider}.0.0"),"version":format!("{provider}.0.0")},
                        "wrapper":{"specifier":"2.0.0","version":"2.0.0"}
                    }});
                }
            }
            if upgraded {
                data["packages"]["runtime@2.0.0"]["peerDependencies"] = json!({"a":"*"});
                data["snapshots"][format!("runtime@2.0.0{suffix}")]["dependencies"] =
                    json!({"a":format!("{provider}.0.0")});
                for name in ["wrapper", "lib"] {
                    data["snapshots"][format!("{name}@{release}.0.0{suffix}")]["transitivePeerDependencies"] =
                        json!(["a"]);
                }
            }
            Lockfile::parse(&data.to_string()).unwrap()
        };
        let base = make(1, 1, false);
        let ours = make(1, 1, true);
        let theirs = make(2, 2, false);
        let before = cfg(&json!({"overrides":{"runtime":"1.0.0"}}));
        let after = cfg(&json!({"overrides":{"runtime":"2.0.0"}}));
        let mut manifests = BTreeMap::from([(
            ".".into(),
            json!({"dependencies":{"a":"*","wrapper":"2.0.0"}}),
        )]);
        for (id, provider) in [("packages/left", 1), ("packages/right", 3)] {
            manifests.insert(
                id.into(),
                json!({"dependencies":{"a":format!("{provider}.0.0"),"wrapper":"2.0.0"}}),
            );
        }
        let patches = BTreeMap::new();
        let context = MergeContext {
            target: MergeTarget::Theirs,
            manifests: &manifests,
            configurations: [&before, &after, &before],
            configuration: &after,
            patches: &patches,
            registry: None,
        };
        let result = merge(&base, &ours, &theirs, Some(&context)).unwrap();
        let data = result.project().unwrap();
        assert_eq!(
            data["importers"]["."]["dependencies"]["wrapper"]["version"],
            "2.0.0(a@2.0.0)"
        );
        for name in ["wrapper", "lib"] {
            assert_eq!(
                data["packages"][format!("{name}@2.0.0")],
                theirs.project().unwrap()["packages"][format!("{name}@2.0.0")]
            );
            assert_eq!(
                data["snapshots"][format!("{name}@2.0.0(a@2.0.0)")]["transitivePeerDependencies"],
                json!(["a"])
            );
        }
        assert_eq!(
            data["snapshots"]["wrapper@2.0.0(a@2.0.0)"]["dependencies"]["lib"],
            "2.0.0(a@2.0.0)"
        );
        assert_eq!(
            data["snapshots"]["lib@2.0.0(a@2.0.0)"]["dependencies"]["runtime"],
            "2.0.0(a@2.0.0)"
        );
        assert_eq!(
            data["snapshots"]["runtime@2.0.0(a@2.0.0)"]["dependencies"]["a"],
            "2.0.0"
        );
        if cycle {
            assert_eq!(
                data["snapshots"]["lib@2.0.0(a@2.0.0)"]["dependencies"]["wrapper"],
                "2.0.0(a@2.0.0)"
            );
        }
        for (id, provider) in [("packages/left", 1), ("packages/right", 3)] {
            assert_eq!(
                data["importers"][id]["dependencies"]["wrapper"]["version"],
                format!("2.0.0(a@{provider}.0.0)")
            );
            assert_eq!(
                data["snapshots"][format!("lib@2.0.0(a@{provider}.0.0)")]["dependencies"]["runtime"],
                format!("2.0.0(a@{provider}.0.0)")
            );
            assert_eq!(
                data["snapshots"][format!("runtime@2.0.0(a@{provider}.0.0)")]["dependencies"]["a"],
                format!("{provider}.0.0")
            );
        }
        result
            .validate(locksmith::ValidateOptions::default())
            .unwrap();
        let repeated = merge(
            &result,
            &result,
            &result,
            Some(&MergeContext {
                configurations: [&after; 3],
                registry: None,
                ..context
            }),
        )
        .unwrap();
        assert_eq!(
            repeated
                .to_yaml(locksmith::FormatOptions::default())
                .unwrap(),
            result.to_yaml(locksmith::FormatOptions::default()).unwrap()
        );
        let mut shadowed = theirs.project().unwrap().clone();
        shadowed["snapshots"]["wrapper@2.0.0"]["dependencies"]["a"] = json!("1.0.0");
        let shadowed = Lockfile::parse(&shadowed.to_string()).unwrap();
        let result = merge(&base, &ours, &shadowed, Some(&context)).unwrap();
        let data = result.project().unwrap();
        for id in [".", "packages/left", "packages/right"] {
            assert_eq!(
                data["importers"][id]["dependencies"]["wrapper"]["version"],
                "2.0.0"
            );
        }
        assert_eq!(
            data["snapshots"]["wrapper@2.0.0"]["dependencies"]["lib"],
            "2.0.0(a@1.0.0)"
        );
        assert_eq!(
            data["snapshots"]["runtime@2.0.0(a@1.0.0)"]["dependencies"]["a"],
            "1.0.0"
        );
        result
            .validate(locksmith::ValidateOptions::default())
            .unwrap();
        let mut linked_manifests = manifests.clone();
        linked_manifests.get_mut(".").unwrap()["dependencies"]["a"] = json!("workspace:*");
        linked_manifests.insert("providers/a".into(), json!({"name":"a","version":"2.0.0"}));
        let linked = merge(
            &base,
            &ours,
            &theirs,
            Some(&MergeContext {
                manifests: &linked_manifests,
                registry: None,
                ..context
            }),
        )
        .unwrap();
        linked
            .validate(locksmith::ValidateOptions::default())
            .unwrap();
        assert_eq!(
            linked.project().unwrap()["importers"]["."]["dependencies"]["wrapper"]["version"],
            "2.0.0(a@providers+a)"
        );
        assert_eq!(
            linked.project().unwrap()["snapshots"]["runtime@2.0.0(a@providers+a)"]["dependencies"]
                ["a"],
            "link:providers/a"
        );

        let nested = |lock: &Lockfile| {
            let mut data = lock.project().unwrap().clone();
            data["settings"]["dedupePeers"] = json!(true);
            data["packages"]["b@1.0.0"] =
                json!({"resolution":{"integrity":"sha512-b"},"peerDependencies":{"c":"*"}});
            data["packages"]["c@1.0.0"] = json!({"resolution":{"integrity":"sha512-c"}});
            data["snapshots"]["b@1.0.0(c@1.0.0)"] = json!({"dependencies":{"c":"1.0.0"}});
            data["snapshots"]["c@1.0.0"] = json!({});
            let keys: Vec<_> = data["snapshots"]
                .as_object()
                .unwrap()
                .keys()
                .filter(|key| key.starts_with("wrapper@") || key.starts_with("lib@"))
                .cloned()
                .collect();
            for key in keys {
                let mut body = data["snapshots"]
                    .as_object_mut()
                    .unwrap()
                    .remove(&key)
                    .unwrap();
                for name in ["wrapper", "lib"] {
                    if let Some(value) = body["dependencies"].get(name).and_then(Value::as_str) {
                        let value = format!("{value}(b@1.0.0)");
                        body["dependencies"][name] = json!(value);
                    }
                }
                if key.starts_with("lib@") {
                    data["packages"][key.split('(').next().unwrap()]["peerDependencies"] =
                        json!({"b":"*"});
                    body["dependencies"]["b"] = json!("1.0.0(c@1.0.0)");
                } else {
                    let peers = body
                        .as_object_mut()
                        .unwrap()
                        .entry("transitivePeerDependencies")
                        .or_insert_with(|| json!([]))
                        .as_array_mut()
                        .unwrap();
                    peers.push(json!("b"));
                }
                data["snapshots"][format!("{key}(b@1.0.0)")] = body;
            }
            for importer in data["importers"].as_object_mut().unwrap().values_mut() {
                let reference = importer["dependencies"]["wrapper"]["version"]
                    .as_str()
                    .unwrap();
                importer["dependencies"]["wrapper"]["version"] =
                    json!(format!("{reference}(b@1.0.0)"));
            }
            Lockfile::parse(&data.to_string()).unwrap()
        };
        let before_nested = cfg(&json!({"overrides":{"runtime":"1.0.0"},"dedupePeers":true}));
        let after_nested = cfg(&json!({"overrides":{"runtime":"2.0.0"},"dedupePeers":true}));
        let result = merge(
            &nested(&base),
            &nested(&ours),
            &nested(&theirs),
            Some(&MergeContext {
                configurations: [&before_nested, &after_nested, &before_nested],
                configuration: &after_nested,
                registry: None,
                ..context
            }),
        )
        .unwrap();
        let data = result.project().unwrap();
        assert_eq!(
            data["snapshots"]["lib@2.0.0(a@2.0.0)(b@1.0.0)"]["dependencies"]["b"],
            "1.0.0(c@1.0.0)"
        );
        result
            .validate(locksmith::ValidateOptions::default())
            .unwrap();
        for (optional, auto_install, dedupe, project_scoped, bound) in [
            (true, true, true, false, true),
            (true, true, false, false, false),
            (true, true, true, true, false),
            (false, false, false, false, false),
            (false, true, false, false, true),
            (false, false, true, false, true),
        ] {
            let adjust = |lock: &Lockfile| {
                let mut data = lock.project().unwrap().clone();
                data["settings"]["autoInstallPeers"] = json!(auto_install);
                if project_scoped {
                    data["settings"]["projectScopedOptionalPeers"] = json!(true);
                }
                if optional && data["packages"].get("runtime@2.0.0").is_some() {
                    data["packages"]["runtime@2.0.0"]["peerDependenciesMeta"] =
                        json!({"a":{"optional":true}});
                    // A nested consumer inherits the same optional peer. Its
                    // donor binding must also follow the final project scope.
                    data["packages"]["nested@1.0.0"] = json!({
                        "resolution":{"integrity":"sha512-nested"},
                        "peerDependencies":{"a":"*"},"peerDependenciesMeta":{"a":{"optional":true}}
                    });
                    data["snapshots"]["runtime@2.0.0(a@1.0.0)"]["dependencies"]["nested"] =
                        json!("1.0.0(a@1.0.0)");
                    data["snapshots"]["nested@1.0.0(a@1.0.0)"] =
                        json!({"optionalDependencies":{"a":"1.0.0"}});
                }
                Lockfile::parse(&data.to_string()).unwrap()
            };
            let source_config = |version| {
                cfg(&json!({
                    "overrides":{"runtime":version},"autoInstallPeers":auto_install,
                    "dedupePeerDependents":dedupe,"projectScopedOptionalPeers":project_scoped
                }))
            };
            let before = source_config("1.0.0");
            let after = source_config("2.0.0");
            let mut manifests = manifests.clone();
            manifests.get_mut(".").unwrap()["dependencies"]
                .as_object_mut()
                .unwrap()
                .remove("a");
            let result = merge(
                &adjust(&base),
                &adjust(&ours),
                &adjust(&theirs),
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
            let data = result.project().unwrap();
            let suffix = if bound { "(a@1.0.0)" } else { "" };
            assert_eq!(
                data["importers"]["."]["dependencies"]["wrapper"]["version"],
                format!("2.0.0{suffix}")
            );
            assert_eq!(
                data["snapshots"][format!("lib@2.0.0{suffix}")]["transitivePeerDependencies"],
                json!(["a"])
            );
            let runtime = &data["snapshots"][format!("runtime@2.0.0{suffix}")];
            if optional {
                assert_eq!(runtime["dependencies"]["nested"], format!("1.0.0{suffix}"));
                assert_eq!(
                    data["snapshots"][format!("nested@1.0.0{suffix}")]["optionalDependencies"]
                        .get("a")
                        .is_some(),
                    bound
                );
            }
            if bound {
                assert_eq!(runtime["dependencies"]["a"], "1.0.0");
            } else {
                assert!(
                    runtime
                        .get("dependencies")
                        .and_then(|deps| deps.get("a"))
                        .is_none()
                );
            }
            assert_eq!(
                inspect_peers(&result, &PeerRules::default(), None).is_empty(),
                optional || bound
            );
            result
                .validate(locksmith::ValidateOptions::default())
                .unwrap();
        }
    }
}

fn merge_after_runtime_drops_its_peer(sibling: bool) -> Lockfile {
    let make = |wrapper: u8, package: u8, runtime: u8| {
        let runtime_suffix = if runtime == 1 { "(immer@1.0.0)" } else { "" };
        let suffix = if runtime == 1 || sibling {
            "(immer@1.0.0)"
        } else {
            ""
        };
        let mut data = json!({
            "lockfileVersion":"9.0","settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
            "overrides":{"package":format!("{package}.0.0"),"runtime":format!("{runtime}.0.0")},
            "importers":{".":{"dependencies":{"wrapper":{"specifier":format!("{wrapper}.0.0"),"version":format!("{wrapper}.0.0{suffix}")}}}},
            "packages":{
                format!("wrapper@{wrapper}.0.0"):{"resolution":{"integrity":"sha512-wrapper"}},
                format!("package@{package}.0.0"):{"resolution":{"integrity":"sha512-package"}},
                format!("runtime@{runtime}.0.0"):{"resolution":{"integrity":"sha512-runtime"}}
            },
            "snapshots":{
                format!("wrapper@{wrapper}.0.0{suffix}"):{"dependencies":{"package":format!("{package}.0.0{suffix}")}},
                format!("package@{package}.0.0{suffix}"):{"dependencies":{"runtime":format!("{runtime}.0.0{runtime_suffix}")}},
                format!("runtime@{runtime}.0.0{runtime_suffix}"):{}
            }
        });
        if runtime == 1 {
            data["packages"]["runtime@1.0.0"]["peerDependencies"] = json!({"immer":"*"});
            data["snapshots"]["runtime@1.0.0(immer@1.0.0)"]["dependencies"] =
                json!({"immer":"1.0.0"});
        }
        if sibling {
            data["packages"]["other@1.0.0"] =
                json!({"resolution":{"integrity":"sha512-other"},"peerDependencies":{"immer":"*"}});
            data["snapshots"]["other@1.0.0(immer@1.0.0)"] =
                json!({"dependencies":{"immer":"1.0.0"}});
            data["snapshots"][format!("package@{package}.0.0{suffix}")]["dependencies"]["other"] =
                "1.0.0(immer@1.0.0)".into();
        }
        if runtime == 1 || sibling {
            data["packages"]["immer@1.0.0"] = json!({"resolution":{"integrity":"sha512-immer"}});
            data["snapshots"]["immer@1.0.0"] = json!({});
            for key in [
                format!("wrapper@{wrapper}.0.0{suffix}"),
                format!("package@{package}.0.0{suffix}"),
            ] {
                data["snapshots"][key]["transitivePeerDependencies"] = json!(["immer"]);
            }
        }
        Lockfile::parse(&data.to_string()).unwrap()
    };
    let configuration = |package, runtime| {
        cfg(
            &json!({"overrides":{"package":format!("{package}.0.0"),"runtime":format!("{runtime}.0.0")}}),
        )
    };
    let base = configuration(1, 1);
    let ours = configuration(2, 1);
    let theirs = configuration(1, 2);
    let final_config = configuration(2, 2);
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"wrapper":"2.0.0"}}))]);
    merge(
        &make(1, 1, 1),
        &make(1, 2, 1),
        &make(2, 1, 2),
        Some(&MergeContext {
            target: MergeTarget::Theirs,
            manifests: &manifests,
            configurations: [&base, &ours, &theirs],
            configuration: &final_config,
            patches: &BTreeMap::new(),
            registry: None,
        }),
    )
    .unwrap()
}

fn assert_upgraded_chain(lock: &Lockfile, expected_parent: &str) {
    let data = lock.project().unwrap();
    assert_eq!(
        data["importers"]["."]["dependencies"]["wrapper"]["version"], expected_parent,
        "workspace reference to wrapper"
    );
    assert_eq!(
        data["snapshots"][format!("wrapper@{expected_parent}")]["dependencies"]["package"],
        expected_parent,
        "wrapper reference to package"
    );
    assert_eq!(
        data["snapshots"][format!("package@{expected_parent}")]["dependencies"]["runtime"],
        "2.0.0",
        "the upgraded runtime does not use immer"
    );
    lock.validate(locksmith::ValidateOptions::default())
        .unwrap();
}

#[test]
fn ordinary_overrides_remove_obsolete_transitive_provider_requirements() {
    let lock = merge_after_runtime_drops_its_peer(false);
    assert_upgraded_chain(&lock, "2.0.0");
    let graph = lock.project().unwrap();
    for parent in ["wrapper@2.0.0", "package@2.0.0"] {
        let inherited = graph["snapshots"][parent]["transitivePeerDependencies"].as_array();
        assert!(
            !inherited.is_some_and(|peers| peers.contains(&json!("immer"))),
            "{parent} no longer has a consumer of immer"
        );
    }
    assert!(graph["packages"].get("immer@1.0.0").is_none());
    assert!(graph["snapshots"].get("immer@1.0.0").is_none());
}

#[test]
fn ordinary_overrides_keep_transitive_providers_used_by_a_sibling() {
    let lock = merge_after_runtime_drops_its_peer(true);
    let version = "2.0.0(immer@1.0.0)";
    assert_upgraded_chain(&lock, version);
    let graph = lock.project().unwrap();
    let snapshots = &graph["snapshots"];
    for parent in ["wrapper", "package"] {
        assert_eq!(
            snapshots[format!("{parent}@{version}")]["transitivePeerDependencies"],
            json!(["immer"]),
            "{parent} inherits immer from the surviving consumer"
        );
    }
    assert_eq!(
        snapshots[format!("package@{version}")]["dependencies"]["other"],
        "1.0.0(immer@1.0.0)"
    );
    assert_eq!(
        snapshots["other@1.0.0(immer@1.0.0)"]["dependencies"]["immer"],
        "1.0.0"
    );
    assert!(graph["packages"].get("immer@1.0.0").is_some());
    assert!(snapshots.get("immer@1.0.0").is_some());
}
