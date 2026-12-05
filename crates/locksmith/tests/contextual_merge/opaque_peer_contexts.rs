use super::{cfg, lock};
use locksmith::{Lockfile, LockfileError, MergeContext, MergeTarget, WorkspaceConfig, merge};
use serde_json::json;
use std::collections::BTreeMap;

#[test]
fn workspace_context_recovers_hashes_with_shadowed_transitive_peers() {
    let make = |a: u8, b: u8, hash: &str| {
        let mut data = lock(a, b, false).project().unwrap().clone();
        data["packages"]["wrapper@1.0.0"] = json!({"resolution":{"integrity":"sha512-wrapper"}});
        data["packages"]["local@1.0.0"] =
            json!({"resolution":{"integrity":"sha512-local"},"peerDependencies":{"a":"*","b":"*"}});
        data["packages"]["a@3.0.0"] = json!({"resolution":{"integrity":"sha512-a3"}});
        data["snapshots"]["a@3.0.0"] = json!({});
        data["snapshots"][format!("local@1.0.0(a@3.0.0)(b@{b}.0.0)")] =
            json!({"dependencies":{"a":"3.0.0","b":format!("{b}.0.0")}});
        data["snapshots"][format!("wrapper@1.0.0({hash})")] = json!({"dependencies":{"lib":format!("1.0.0(a@{a}.0.0)(b@{b}.0.0)"),"local":format!("1.0.0(a@3.0.0)(b@{b}.0.0)")},"transitivePeerDependencies":["a","b"]});
        data["importers"]["."]["dependencies"]
            .as_object_mut()
            .unwrap()
            .remove("lib");
        data["importers"]["."]["dependencies"]["wrapper"] =
            json!({"specifier":"1.0.0","version":format!("1.0.0({hash})")});
        Lockfile::parse(&data.to_string()).unwrap()
    };
    let base = make(1, 1, "bff246112e0e73444993332af97741a4");
    let ours = make(2, 1, "9ce283e4780c68eed3dd89aeb9cb67a4");
    let theirs = make(1, 2, "1b449cb0abeb74747f6b778d225da4b0");
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{"a":"2.0.0","b":"2.0.0","wrapper":"1.0.0"}}),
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
    let output = merge(&base, &ours, &theirs, Some(&context)).unwrap();
    let data = output.project().unwrap();
    let wrapper = data["importers"]["."]["dependencies"]["wrapper"]["version"]
        .as_str()
        .unwrap();
    assert_eq!(wrapper, "1.0.0(06ce7e7c3b17c0697fd17d45286369ad)");
    let local = data["snapshots"][format!("wrapper@{wrapper}")]["dependencies"]["local"]
        .as_str()
        .unwrap();
    assert_eq!(local, "1.0.0(a@3.0.0)(b@2.0.0)");
    assert_eq!(
        data["snapshots"][format!("local@{local}")]["dependencies"]["a"],
        "3.0.0"
    );
}

#[test]
fn hashed_parents_recover_peers_bound_only_in_deduplicated_descendants() {
    use sha2::{Digest, Sha256};
    let fixed: Vec<_> = (0..3)
        .map(|i| format!("@scope/{i}-{}", "provider-".repeat(22)))
        .collect();
    let prefix: String = fixed.iter().map(|name| format!("{name}@1.0.0)(")).collect();
    for optional in [true, false] {
        let identity = |a, b| {
            let hash: String = Sha256::digest(format!("{prefix}a@{a}.0.0)(b@{b}.0.0"))[..16]
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect();
            format!("1.0.0({hash})")
        };
        let make = |a, b| {
            let mut data = lock(a, b, false).project().unwrap().clone();
            data["packages"]["wrapper@1.0.0"] =
                json!({"resolution":{"integrity":"sha512-wrapper"}});
            data["packages"]["optional@1.0.0"] = json!({
                "resolution":{"integrity":"sha512-optional"},"peerDependencies":{"x":"*","y":"*"},
                "peerDependenciesMeta":{"x":{"optional":optional},"y":{"optional":optional}}
            });
            for name in ["x", "y"] {
                data["packages"][format!("{name}@1.0.0")] =
                    json!({"resolution":{"integrity":format!("sha512-{name}")}});
                data["snapshots"][format!("{name}@1.0.0")] = json!({});
                data["importers"]["."]["dependencies"][name] =
                    json!({"specifier":"1.0.0","version":"1.0.0"});
            }
            data["snapshots"]["optional@1.0.0(x@1.0.0)(y@1.0.0)"] =
                json!({"dependencies":{"x":"1.0.0","y":"1.0.0"}});
            data["snapshots"][format!("wrapper@{}", identity(a, b))] = json!({"dependencies":{
            "lib":format!("1.0.0(a@{a}.0.0)(b@{b}.0.0)"),"optional":"1.0.0(x@1.0.0)(y@1.0.0)"
        },"transitivePeerDependencies":["a","b","x","y"]});
            for name in &fixed {
                data["packages"][format!("{name}@1.0.0")] =
                    json!({"resolution":{"integrity":"sha512-fixed"}});
                data["snapshots"][format!("{name}@1.0.0")] = json!({});
                data["packages"]["wrapper@1.0.0"]["peerDependencies"][name] = json!("*");
                data["snapshots"][format!("wrapper@{}", identity(a, b))]["dependencies"][name] =
                    json!("1.0.0");
                data["importers"]["."]["dependencies"][name] =
                    json!({"specifier":"1.0.0","version":"1.0.0"});
            }
            data["importers"]["."]["dependencies"]
                .as_object_mut()
                .unwrap()
                .remove("lib");
            data["importers"]["."]["dependencies"]["wrapper"] =
                json!({"specifier":"1.0.0","version":identity(a,b)});
            Lockfile::parse(&data.to_string()).unwrap()
        };
        let mut root = json!({"dependencies":{"a":"2.0.0","b":"2.0.0","wrapper":"1.0.0","x":"1.0.0","y":"1.0.0"}});
        for name in &fixed {
            root["dependencies"][name] = json!("1.0.0");
        }
        let manifests = BTreeMap::from([(".".into(), root)]);
        let config = cfg(&json!({}));
        let patches = BTreeMap::new();
        let result = merge(
            &make(1, 1),
            &make(2, 1),
            &make(1, 2),
            Some(&MergeContext {
                target: MergeTarget::Theirs,
                manifests: &manifests,
                configurations: [&config; 3],
                configuration: &config,
                patches: &patches,
                registry: None,
            }),
        )
        .unwrap();
        result
            .validate(locksmith::ValidateOptions::default())
            .unwrap();
        let data = result.project().unwrap();
        assert_eq!(
            data["importers"]["."]["dependencies"]["wrapper"]["version"],
            identity(2, 2)
        );
        assert_eq!(
            data["snapshots"][format!("wrapper@{}", identity(2, 2))]["dependencies"]["optional"],
            "1.0.0(x@1.0.0)(y@1.0.0)"
        );
    }
}

#[test]
fn flat_transitive_hashes_preserve_distinct_nested_provider_contexts() {
    use sha2::{Digest, Sha256};
    let make = |a: u8, b: u8| {
        let mut data = lock(a, b, false).project().unwrap().clone();
        let text = format!("a@{a}.0.0)(b@{b}.0.0)(provider@1.0.0");
        let hash: String = Sha256::digest(text.as_bytes())[..16]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let wrapper = format!("wrapper@1.0.0({hash})");
        data["packages"]["wrapper@1.0.0"] = json!({"resolution":{"integrity":"sha512-wrapper"}});
        data["snapshots"][&wrapper] = json!({"dependencies":{"lib":format!("1.0.0(a@{a}.0.0)(b@{b}.0.0)")},"transitivePeerDependencies":["a","b","provider"]});
        data["importers"]["."]["dependencies"]
            .as_object_mut()
            .unwrap()
            .remove("lib");
        data["importers"]["."]["dependencies"]["wrapper"] =
            json!({"specifier":"1.0.0","version":format!("1.0.0({hash})")});
        data["packages"]["provider@1.0.0"] =
            json!({"resolution":{"integrity":"sha512-provider"},"peerDependencies":{"x":"*"}});
        data["packages"]["lib@1.0.0"]["peerDependencies"]["provider"] = json!("*");
        let old_lib = format!("lib@1.0.0(a@{a}.0.0)(b@{b}.0.0)");
        let lib_ref = format!("1.0.0(a@{a}.0.0)(b@{b}.0.0)(provider@1.0.0(x@1.0.0))");
        let mut lib = data["snapshots"]
            .as_object_mut()
            .unwrap()
            .remove(&old_lib)
            .unwrap();
        lib["dependencies"]["provider"] = json!("1.0.0(x@1.0.0)");
        data["snapshots"][format!("lib@{lib_ref}")] = lib;
        data["snapshots"][&wrapper]["dependencies"]["lib"] = json!(lib_ref);
        for (name, x) in [("left", 1), ("right", 2)] {
            data["packages"][format!("x@{x}.0.0")] = json!({"resolution":{"integrity":"sha512-x"}});
            data["snapshots"][format!("x@{x}.0.0")] = json!({});
            data["snapshots"][format!("provider@1.0.0(x@{x}.0.0)")] =
                json!({"dependencies":{"x":format!("{x}.0.0")}});
            data["packages"][format!("{name}@1.0.0")] = json!({"resolution":{"integrity":"sha512-child"},"peerDependencies":{"provider":"*"}});
            let reference = format!("1.0.0(provider@1.0.0(x@{x}.0.0))");
            data["snapshots"][format!("{name}@{reference}")] =
                json!({"dependencies":{"provider":format!("1.0.0(x@{x}.0.0)")}});
            data["snapshots"][&wrapper]["dependencies"][name] = json!(reference);
        }
        // A second version appears in a descendant's scope; only the source
        // hash identifies which version belongs to the wrapper's peer context.
        data["packages"]["provider@2.0.0"] = json!({"resolution":{"integrity":"sha512-provider2"}});
        data["snapshots"]["provider@2.0.0"] = json!({});
        data["packages"]["shadow@1.0.0"] =
            json!({"resolution":{"integrity":"sha512-shadow"},"peerDependencies":{"provider":"*"}});
        data["snapshots"]["shadow@1.0.0(provider@2.0.0)"] =
            json!({"dependencies":{"provider":"2.0.0"}});
        data["snapshots"][&wrapper]["dependencies"]["shadow"] = json!("1.0.0(provider@2.0.0)");
        Lockfile::parse(&data.to_string()).unwrap()
    };
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{"a":"2.0.0","b":"2.0.0","wrapper":"1.0.0"}}),
    )]);
    let config = cfg(&json!({}));
    let patches = BTreeMap::new();
    let context = MergeContext {
        target: MergeTarget::Theirs,
        manifests: &manifests,
        configurations: [&config; 3],
        configuration: &config,
        patches: &patches,
        registry: None,
    };
    let output = merge(&make(1, 1), &make(2, 1), &make(1, 2), Some(&context)).unwrap();
    output
        .validate(locksmith::ValidateOptions::default())
        .unwrap();
    let mut expected = make(2, 2).project().unwrap().clone();
    for name in ["a", "b"] {
        expected["importers"]["."]["dependencies"][name]["specifier"] =
            manifests["."]["dependencies"][name].clone();
    }
    assert_eq!(output.project(), Some(&expected));
}

#[test]
fn an_existing_opaque_instance_is_reused_in_its_unchanged_provider_context() {
    // Treat an unverified hash as an opaque identity supplied by a lockfile.
    let suffix = "ffffffffffffffffffffffffffffffff";
    let make = |provider: u8| {
        let mut data = lock(1, 1, false).project().unwrap().clone();
        let body = data["snapshots"]
            .as_object_mut()
            .unwrap()
            .remove("lib@1.0.0(a@1.0.0)(b@1.0.0)")
            .unwrap();
        data["snapshots"][format!("lib@1.0.0({suffix})")] = body;
        data["importers"]["."]["dependencies"]["lib"]["version"] =
            json!(format!("1.0.0({suffix})"));
        data["importers"]["."]["dependencies"]["a"]["version"] = json!(format!("{provider}.0.0"));
        data["packages"][format!("a@{provider}.0.0")] =
            json!({"resolution":{"integrity":"sha512-a"}});
        data["snapshots"][format!("a@{provider}.0.0")] = json!({});
        Lockfile::parse(&data.to_string()).unwrap()
    };
    let base = make(1);
    let ours = make(2);
    let config = WorkspaceConfig::default();
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{"a":"2.0.0","b":"1.0.0","lib":"1.0.0"}}),
    )]);
    let patches = BTreeMap::new();
    let result = merge(
        &base,
        &ours,
        &base,
        Some(&MergeContext {
            target: MergeTarget::Theirs,
            manifests: &manifests,
            configurations: [&config; 3],
            configuration: &config,
            patches: &patches,
            registry: None,
        }),
    )
    .unwrap();
    result
        .validate(locksmith::ValidateOptions::default())
        .unwrap();
    assert_eq!(
        result.project().unwrap()["importers"]["."]["dependencies"]["a"]["version"],
        "2.0.0"
    );
    assert_eq!(
        result.project().unwrap()["importers"]["."]["dependencies"]["lib"]["version"],
        format!("1.0.0({suffix})")
    );
    assert_eq!(
        result.project().unwrap()["snapshots"][format!("lib@1.0.0({suffix})")]["dependencies"]["a"],
        "1.0.0"
    );
}

#[test]
fn opaque_context_candidates_are_selected_separately_for_each_workspace() {
    use sha2::{Digest, Sha256};
    let opaque = "1.0.0(ffffffffffffffffffffffffffffffff)";
    let make = |changed: bool| {
        let mut data = lock(if changed { 2 } else { 1 }, 1, false)
            .project()
            .unwrap()
            .clone();
        let other = lock(if changed { 4 } else { 3 }, 1, false)
            .project()
            .unwrap()
            .clone();
        for section in ["packages", "snapshots"] {
            data[section]
                .as_object_mut()
                .unwrap()
                .extend(other[section].as_object().unwrap().clone());
        }
        let left = data["importers"]["."].clone();
        data["importers"] = json!({".":{},"left":left,"right":other["importers"]["."]});
        if !changed {
            data["packages"]["child@1.0.0"] = json!({"resolution":{"integrity":"sha512-child"}});
            data["snapshots"][format!("child@{opaque}")] = json!({
                "dependencies":{"left":"1.0.0(a@1.0.0)","right":"1.0.0(a@3.0.0)"},
                "transitivePeerDependencies":["a"]
            });
            for (name, a) in [("left", 1), ("right", 3)] {
                data["packages"][format!("{name}@1.0.0")] = json!({"resolution":{"integrity":format!("sha512-{name}")},"peerDependencies":{"a":"*"}});
                data["snapshots"][format!("{name}@1.0.0(a@{a}.0.0)")] =
                    json!({"dependencies":{"a":format!("{a}.0.0")}});
                data["snapshots"][format!("lib@1.0.0(a@{a}.0.0)(b@1.0.0)")]["dependencies"]["child"] =
                    json!(opaque);
            }
        }
        Lockfile::parse(&data.to_string()).unwrap()
    };
    let input = make(false);
    let ours = make(true);
    let config = cfg(&json!({"resolvePeersFromWorkspaceRoot":false}));
    let manifests = BTreeMap::from([
        (".".into(), json!({})),
        (
            "left".into(),
            json!({"dependencies":{"a":"2.0.0","b":"1.0.0","lib":"1.0.0"}}),
        ),
        (
            "right".into(),
            json!({"dependencies":{"a":"4.0.0","b":"1.0.0","lib":"1.0.0"}}),
        ),
    ]);
    let result = merge(
        &input,
        &ours,
        &input,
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
    result
        .validate(locksmith::ValidateOptions::default())
        .unwrap();
    let data = result.project().unwrap();
    for (workspace, a, left, right) in [("left", 2, 2, 3), ("right", 4, 1, 4)] {
        let hash: String = Sha256::digest(format!("a@{a}.0.0").as_bytes())[..16]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let child = format!("1.0.0({hash})");
        let lib = data["importers"][workspace]["dependencies"]["lib"]["version"]
            .as_str()
            .unwrap();
        assert_eq!(
            data["snapshots"][format!("lib@{lib}")]["dependencies"]["child"],
            child
        );
        for (name, value) in [("left", left), ("right", right)] {
            assert_eq!(
                data["snapshots"][format!("child@{child}")]["dependencies"][name],
                format!("1.0.0(a@{value}.0.0)")
            );
        }
    }
}

#[test]
fn opaque_children_require_edge_or_enclosing_context_evidence() {
    use sha2::{Digest, Sha256};
    for child_peer in ["z", "a", "ambiguous", "unbound"] {
        let mut data = lock(1, 1, false).project().unwrap().clone();
        let opaque = "1.0.0(ffffffffffffffffffffffffffffffff)";
        data["packages"]["child@1.0.0"] =
            json!({"resolution":{"integrity":"sha512-child"},"peerDependencies":{child_peer:"*"}});
        data["packages"]["z@1.0.0"] = json!({"resolution":{"integrity":"sha512-z"}});
        data["snapshots"]["z@1.0.0"] = json!({});
        data["snapshots"][format!("child@{opaque}")] = json!({"dependencies":{child_peer:"1.0.0"}});
        if matches!(child_peer, "ambiguous" | "unbound") {
            let peer = if child_peer == "unbound" { "c" } else { "a" };
            data["packages"]["child@1.0.0"]
                .as_object_mut()
                .unwrap()
                .remove("peerDependencies");
            data["snapshots"][format!("child@{opaque}")] = json!({"dependencies":{"left":format!("1.0.0({peer}@1.0.0)"),"right":format!("1.0.0({peer}@3.0.0)")},"transitivePeerDependencies":[peer]});
            if child_peer == "unbound" {
                data["packages"]["child@1.0.0"]["peerDependencies"] = json!({"a":"*"});
                data["snapshots"][format!("child@{opaque}")]["dependencies"]["a"] = json!("1.0.0");
            }
            for (name, a) in [("left", 1), ("right", 3)] {
                data["packages"][format!("{peer}@{a}.0.0")] =
                    json!({"resolution":{"integrity":format!("sha512-{peer}{a}")}});
                data["snapshots"][format!("{peer}@{a}.0.0")] = json!({});
                data["packages"][format!("{name}@1.0.0")] =
                    json!({"resolution":{"integrity":"sha512-leaf"},"peerDependencies":{peer:"*"}});
                data["snapshots"][format!("{name}@1.0.0({peer}@{a}.0.0)")] =
                    json!({"dependencies":{peer:format!("{a}.0.0")}});
            }
        }
        data["snapshots"]["lib@1.0.0(a@1.0.0)(b@1.0.0)"]["dependencies"]["child"] = json!(opaque);
        data["snapshots"]["lib@1.0.0(a@1.0.0)(b@1.0.0)"]["dependencies"]["z"] = json!("1.0.0");
        let input = Lockfile::parse(&data.to_string()).unwrap();
        let ours = lock(2, 1, false);
        let config = WorkspaceConfig::default();
        let manifests = BTreeMap::from([(
            ".".into(),
            json!({"dependencies":{"a":"2.0.0","b":"1.0.0","lib":"1.0.0"}}),
        )]);
        let patches = BTreeMap::new();
        let result = merge(
            &input,
            &ours,
            &input,
            Some(&MergeContext {
                target: MergeTarget::Theirs,
                manifests: &manifests,
                configurations: [&config; 3],
                configuration: &config,
                patches: &patches,
                registry: None,
            }),
        );
        if child_peer == "unbound" {
            assert!(matches!(
                result,
                Err(LockfileError::ResolutionRequired { .. })
            ));
        } else {
            let result = result.unwrap();
            result
                .validate(locksmith::ValidateOptions::default())
                .unwrap();
            let reconstructed = format!(
                "1.0.0({})",
                Sha256::digest(b"a@2.0.0")[..16]
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect::<String>()
            );
            let expected = if matches!(child_peer, "a" | "ambiguous") {
                reconstructed.as_str()
            } else {
                opaque
            };
            assert_eq!(
                result.project().unwrap()["snapshots"]["lib@1.0.0(a@2.0.0)(b@1.0.0)"]["dependencies"]
                    ["child"],
                expected
            );
            if child_peer == "ambiguous" {
                assert_eq!(
                    result.project().unwrap()["snapshots"][format!("child@{expected}")]["dependencies"],
                    json!({"left":"1.0.0(a@2.0.0)","right":"1.0.0(a@3.0.0)"})
                );
            } else {
                assert_eq!(
                    result.project().unwrap()["snapshots"][format!("child@{expected}")]["dependencies"]
                        [child_peer],
                    if child_peer == "a" { "2.0.0" } else { "1.0.0" }
                );
            }
        }
    }
}

#[test]
fn unchanged_opaque_descendants_survive_new_peer_requirements() {
    let opaque = "1.0.0(ffffffffffffffffffffffffffffffff)";
    let make = |wrapper: u8, runtime: u8| {
        let mut data = json!({
            "lockfileVersion":"9.0",
            "settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
            "overrides":{"runtime":format!("{runtime}.0.0")},
            "importers":{".":{"dependencies":{
                "wrapper":{"specifier":format!("{wrapper}.0.0"),"version":format!("{wrapper}.0.0(c@1.0.0)")},
                "c":{"specifier":"1.0.0","version":"1.0.0"}
            }}},
            "packages":{
                format!("wrapper@{wrapper}.0.0"):{"resolution":{"integrity":"sha512-wrapper"}},
                format!("runtime@{runtime}.0.0"):{"resolution":{"integrity":"sha512-runtime"}},
                format!("branch@{wrapper}.0.0"):{"resolution":{"integrity":"sha512-branch"}},
                "opaque@1.0.0":{"resolution":{"integrity":"sha512-opaque"},"peerDependencies":{"c":"*"}},
                "c@1.0.0":{"resolution":{"integrity":"sha512-c"}}
            },
            "snapshots":{
                format!("wrapper@{wrapper}.0.0(c@1.0.0)"):{"dependencies":{"opaque":opaque,"branch":format!("{wrapper}.0.0")},"transitivePeerDependencies":["c"]},
                format!("branch@{wrapper}.0.0"):{"dependencies":{"runtime":format!("{runtime}.0.0")}},
                format!("runtime@{runtime}.0.0"):{},
                format!("opaque@{opaque}"):{"dependencies":{"c":"1.0.0"}},
                "c@1.0.0":{}
            }
        });
        if runtime == 2 {
            data["packages"]["runtime@2.0.0"]["peerDependencies"] = json!({"c":"*"});
            data["snapshots"]
                .as_object_mut()
                .unwrap()
                .remove("runtime@2.0.0");
            data["snapshots"]["runtime@2.0.0(c@1.0.0)"] = json!({"dependencies":{"c":"1.0.0"}});
            data["snapshots"]
                .as_object_mut()
                .unwrap()
                .remove(&format!("branch@{wrapper}.0.0"));
            data["snapshots"][format!("branch@{wrapper}.0.0(c@1.0.0)")] = json!({"dependencies":{"runtime":"2.0.0(c@1.0.0)"},"transitivePeerDependencies":["c"]});
            data["snapshots"][format!("wrapper@{wrapper}.0.0(c@1.0.0)")]["dependencies"]["branch"] =
                json!(format!("{wrapper}.0.0(c@1.0.0)"));
        }
        Lockfile::parse(&data.to_string()).unwrap()
    };
    let before = cfg(&json!({"overrides":{"runtime":"1.0.0"}}));
    let after = cfg(&json!({"overrides":{"runtime":"2.0.0"}}));
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{"wrapper":"2.0.0","c":"1.0.0"}}),
    )]);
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
    result
        .validate(locksmith::ValidateOptions::default())
        .unwrap();
    let data = result.project().unwrap();
    assert_eq!(
        data["snapshots"]["wrapper@2.0.0(c@1.0.0)"]["dependencies"]["opaque"],
        opaque
    );
    assert_eq!(
        data["snapshots"]["branch@2.0.0(c@1.0.0)"]["dependencies"]["runtime"],
        "2.0.0(c@1.0.0)"
    );
}

#[test]
fn opaque_flat_contexts_accept_enclosing_providers_absent_from_descendant_bindings() {
    use sha2::{Digest, Sha256};
    let make = |b| {
        let mut data = lock(5, b, false).project().unwrap().clone();
        data["settings"]["dedupePeers"] = json!(true);
        if b == 1 {
            let child = "1.0.0(ffffffffffffffffffffffffffffffff)";
            data["packages"]["child@1.0.0"] =
                json!({"resolution":{"integrity":"sha512-child"},"peerDependencies":{"b":"*"}});
            data["snapshots"][format!("child@{child}")] = json!({"dependencies":{"b":"1.0.0","left":"1.0.0(a@1.0.0)","right":"1.0.0(a@3.0.0)"},"transitivePeerDependencies":["a"]});
            data["snapshots"]["lib@1.0.0(a@5.0.0)(b@1.0.0)"]["dependencies"]["child"] =
                json!(child);
            for (name, a) in [("left", 1), ("right", 3)] {
                data["packages"][format!("a@{a}.0.0")] =
                    json!({"resolution":{"integrity":format!("sha512-a{a}")}});
                data["snapshots"][format!("a@{a}.0.0")] = json!({});
                data["packages"][format!("{name}@1.0.0")] = json!({"resolution":{"integrity":format!("sha512-{name}")},"peerDependencies":{"a":"*"}});
                data["snapshots"][format!("{name}@1.0.0(a@{a}.0.0)")] =
                    json!({"dependencies":{"a":format!("{a}.0.0")}});
            }
        }
        Lockfile::parse(&data.to_string()).unwrap()
    };
    let config = cfg(&json!({"dedupePeers":true}));
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{"lib":"1.0.0","a":"5.0.0","b":"2.0.0"}}),
    )]);
    let result = merge(
        &make(1),
        &make(2),
        &make(1),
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
    let hash: String = Sha256::digest(b"a@5.0.0)(b@2.0.0")[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let child = format!("1.0.0({hash})");
    let data = result.project().unwrap();
    assert_eq!(
        data["snapshots"]["lib@1.0.0(a@5.0.0)(b@2.0.0)"]["dependencies"]["child"],
        child
    );
    assert_eq!(
        data["snapshots"][format!("child@{child}")]["dependencies"],
        json!({"b":"2.0.0","left":"1.0.0(a@1.0.0)","right":"1.0.0(a@3.0.0)"})
    );
    result
        .validate(locksmith::ValidateOptions::default())
        .unwrap();
}
