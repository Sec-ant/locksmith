use super::{cfg, lock};
use locksmith::{
    Lockfile, LockfileError, MergeContext, MergeTarget, PeerRules, inspect_peers, merge,
};
use serde_json::json;
use std::collections::BTreeMap;

#[test]
fn new_peer_requirements_preserve_other_peers_existing_policy() {
    let make = |wrapper: u8, upgraded: bool| {
        let runtime = if upgraded { 2 } else { 1 };
        let peers = if upgraded {
            "(a@1.0.0)(b@1.0.0(d@2.0.0))"
        } else {
            "(b@1.0.0(d@2.0.0))"
        };
        let runtime_peers = if upgraded { "(a@1.0.0)" } else { "" };
        let mut data = json!({
            "lockfileVersion":"9.0",
            "settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
            "overrides":{"runtime":format!("{runtime}.0.0")},
            "importers":{".":{"dependencies":{
                "wrapper":{"specifier":format!("{wrapper}.0.0"),"version":format!("{wrapper}.0.0{peers}")},
                "a":{"specifier":"1.0.0","version":"1.0.0"},
                "b":{"specifier":"1.0.0","version":"1.0.0(d@1.0.0)"}
            }}},
            "packages":{
                format!("wrapper@{wrapper}.0.0"):{"resolution":{"integrity":"sha512-wrapper"},"peerDependencies":{"b":"*"}},
                format!("runtime@{runtime}.0.0"):{"resolution":{"integrity":"sha512-runtime"}},
                "a@1.0.0":{"resolution":{"integrity":"sha512-a"}},
                "b@1.0.0":{"resolution":{"integrity":"sha512-b"},"peerDependencies":{"d":"*"}},
                "d@1.0.0":{"resolution":{"integrity":"sha512-d1"}},
                "d@2.0.0":{"resolution":{"integrity":"sha512-d2"}}
            },
            "snapshots":{
                format!("wrapper@{wrapper}.0.0{peers}"):{"dependencies":{"runtime":format!("{runtime}.0.0{runtime_peers}"),"b":"1.0.0(d@2.0.0)"}},
                format!("runtime@{runtime}.0.0{runtime_peers}"):{},
                "a@1.0.0":{},
                "b@1.0.0(d@1.0.0)":{"dependencies":{"d":"1.0.0"}},
                "b@1.0.0(d@2.0.0)":{"dependencies":{"d":"2.0.0"}},
                "d@1.0.0":{},"d@2.0.0":{}
            }
        });
        if upgraded {
            data["packages"]["runtime@2.0.0"]["peerDependencies"] = json!({"a":"*"});
            data["snapshots"]["runtime@2.0.0(a@1.0.0)"] = json!({"dependencies":{"a":"1.0.0"}});
            data["snapshots"][format!("wrapper@{wrapper}.0.0{peers}")]["transitivePeerDependencies"] =
                json!(["a"]);
        }
        Lockfile::parse(&data.to_string()).unwrap()
    };
    let before = cfg(&json!({"overrides":{"runtime":"1.0.0"}}));
    let after = cfg(&json!({"overrides":{"runtime":"2.0.0"}}));
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{"wrapper":"2.0.0","a":"1.0.0","b":"1.0.0"}}),
    )]);
    let result = merge(
        &make(1, false),
        &make(1, true),
        &make(2, false),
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
        data["importers"]["."]["dependencies"]["wrapper"]["version"],
        "2.0.0(a@1.0.0)(b@1.0.0(d@2.0.0))"
    );
    assert_eq!(
        data["snapshots"]["wrapper@2.0.0(a@1.0.0)(b@1.0.0(d@2.0.0))"]["dependencies"]["b"],
        "1.0.0(d@2.0.0)"
    );
    assert!(inspect_peers(&result, &PeerRules::default(), None).is_empty());
}

#[test]
fn changing_one_provider_preserves_existing_policy_for_unchanged_providers() {
    let make = |b| {
        let mut data = lock(2, b, false).project().unwrap().clone();
        data["importers"]["."]["dependencies"]["a"] =
            json!({"specifier":"1.0.0","version":"1.0.0"});
        data["packages"]["a@1.0.0"] = json!({"resolution":{"integrity":"sha512-a"}});
        data["snapshots"]["a@1.0.0"] = json!({});
        data["packages"]["lib@1.0.0"]["peerDependencies"]["a"] = json!("^2");
        Lockfile::parse(&data.to_string()).unwrap()
    };
    let base = make(1);
    let changed = make(2);
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{"a":"1.0.0","b":"2.0.0","lib":"1.0.0"}}),
    )]);
    let config = json!({});
    let patches = BTreeMap::new();
    let result = merge(
        &base,
        &changed,
        &base,
        Some(&MergeContext {
            target: MergeTarget::Theirs,
            manifests: &manifests,
            configurations: [&cfg(&config); 3],
            configuration: &cfg(&config),
            patches: &patches,
            registry: None,
        }),
    )
    .unwrap();
    assert_eq!(
        result.project().unwrap()["importers"]["."]["dependencies"]["lib"]["version"],
        "1.0.0(a@2.0.0)(b@2.0.0)"
    );
    assert!(inspect_peers(&result, &PeerRules::default(), None).is_empty());
}

#[test]
fn competing_new_peer_providers_use_the_consumers_declared_range() {
    for (runner, range, expected, prerelease, child_range) in [
        (None, "2.0.0", Some("2.0.0"), false, None),
        (None, "1.0.0", Some("1.0.0"), false, None),
        (None, "*", None, false, None),
        (None, "3.0.0", None, false, None),
        (None, "1.0.0", None, true, None),
        (None, ">=1.0.0-beta <2.0.0", Some("1.0.0-beta"), true, None),
        (None, "*", Some("2.0.0"), false, Some("2.0.0")),
        // The explicit pnpm resolver allows a prerelease at the release core.
        (Some("10.34.9"), "1.0.0", Some("1.0.0-beta"), true, None),
        // Both locked candidates satisfy the pnpm range; no unique evidence.
        (Some("10.34.9"), "*", None, true, None),
    ] {
        let first = if prerelease { "1.0.0-beta" } else { "1.0.0" };
        let make = |wrapper: u8, upgraded: bool| {
            let runtime = if upgraded { 2 } else { 1 };
            let mut data = json!({
                "lockfileVersion":"9.0",
                "settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
                "overrides":{"left":format!("{runtime}.0.0"),"right":format!("{runtime}.0.0")},
                "importers":{".":{"dependencies":{"wrapper":{"specifier":format!("{wrapper}.0.0"),"version":format!("{wrapper}.0.0")}}}},
                "packages":{
                    format!("wrapper@{wrapper}.0.0"): {"resolution":{"integrity":"sha512-wrapper"}},
                    format!("a@{first}"):{"resolution":{"integrity":"sha512-a1"}},
                    "a@2.0.0":{"resolution":{"integrity":"sha512-a2"}}
                },
                "snapshots":{
                    format!("wrapper@{wrapper}.0.0"): {"dependencies":{}},
                    format!("a@{first}"):{},"a@2.0.0":{}
                }
            });
            for (name, a) in [("left", first), ("right", "2.0.0")] {
                let suffix = if upgraded {
                    format!("(a@{a})")
                } else {
                    String::new()
                };
                data["packages"][format!("{name}@{runtime}.0.0")] =
                    json!({"resolution":{"integrity":format!("sha512-{name}")}});
                data["snapshots"][format!("{name}@{runtime}.0.0{suffix}")] = json!({});
                data["snapshots"][format!("wrapper@{wrapper}.0.0")]["dependencies"][name] =
                    json!(format!("{runtime}.0.0{suffix}"));
                if upgraded {
                    data["packages"][format!("{name}@2.0.0")]["peerDependencies"] =
                        json!({"a":range});
                    data["snapshots"][format!("{name}@2.0.0{suffix}")]["dependencies"] =
                        json!({"a":a});
                    if name == "left"
                        && let Some(range) = child_range
                    {
                        data["packages"]["child@1.0.0"] = json!({"resolution":{"integrity":"sha512-child"},"peerDependencies":{"a":range}});
                        data["snapshots"][format!("child@1.0.0{suffix}")] =
                            json!({"dependencies":{"a":a}});
                        data["snapshots"][format!("left@2.0.0{suffix}")]["dependencies"]["child"] =
                            json!(format!("1.0.0{suffix}"));
                    }
                }
            }
            Lockfile::parse(&data.to_string()).unwrap()
        };
        let config = |value| match runner {
            Some(runner) => {
                locksmith::WorkspaceConfig::from_pnpm_version(&value, &runner.parse().unwrap())
                    .unwrap()
            }
            None => cfg(&value),
        };
        let before = config(json!({"overrides":{"left":"1.0.0","right":"1.0.0"}}));
        let after = config(json!({"overrides":{"left":"2.0.0","right":"2.0.0"}}));
        for explicit in [false, true] {
            let mut manifests =
                BTreeMap::from([(".".into(), json!({"dependencies":{"wrapper":"2.0.0"}}))]);
            if explicit {
                manifests.get_mut(".").unwrap()["dependencies"]["a"] = json!(first);
            }
            let result = merge(
                &make(1, false),
                &make(1, true),
                &make(2, false),
                Some(&MergeContext {
                    target: MergeTarget::Theirs,
                    manifests: &manifests,
                    configurations: [&before, &after, &before],
                    configuration: &after,
                    patches: &BTreeMap::new(),
                    registry: None,
                }),
            );
            if let Some(a) = explicit.then_some(first).or(expected) {
                let result = result.unwrap();
                result
                    .validate(locksmith::ValidateOptions::default())
                    .unwrap();
                let data = result.project().unwrap();
                let wrapper = data["importers"]["."]["dependencies"]["wrapper"]["version"]
                    .as_str()
                    .unwrap();
                for name in ["left", "right"] {
                    assert_eq!(
                        data["snapshots"][format!("wrapper@{wrapper}")]["dependencies"][name],
                        format!("2.0.0(a@{a})")
                    );
                    assert_eq!(
                        data["snapshots"][format!("{name}@2.0.0(a@{a})")]["dependencies"]["a"],
                        a
                    );
                }
                if child_range.is_some() {
                    assert_eq!(
                        data["snapshots"][format!("child@1.0.0(a@{a})")]["dependencies"]["a"],
                        a
                    );
                }
            } else {
                assert!(
                    matches!(result, Err(LockfileError::ResolutionRequired { .. })),
                    "{runner:?}, {range}: {result:?}"
                );
            }
        }
    }
}

#[test]
fn changed_peer_selectors_require_an_unmodified_declaration_witness() {
    let before = cfg(&json!({"overrides":{"a":"1.0.0"}}));
    let make = |populated: bool, overridden: bool| {
        let mut data = json!({"lockfileVersion":"9.0","settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},"importers":{".":{}}});
        if overridden {
            data["overrides"] = json!({"a":"1.0.0"});
        }
        if populated {
            data["importers"]["."] =
                json!({"dependencies":{"lib":{"specifier":"1.0.0","version":"1.0.0(a@1.0.0)"}}});
            data["packages"] = json!({"lib@1.0.0":{"resolution":{"integrity":"sha512-lib"},"peerDependencies":{"a":"1.0.0"},"peerDependenciesMeta":{"a":{"optional":true}}},"a@1.0.0":{"resolution":{"integrity":"sha512-a"}}});
            data["snapshots"] =
                json!({"lib@1.0.0(a@1.0.0)":{"dependencies":{"a":"1.0.0"}},"a@1.0.0":{}});
        }
        Lockfile::parse(&data.to_string()).unwrap()
    };
    for overrides in [json!({}), json!({"a@1":"1.0.0"})] {
        let after = cfg(&json!({"overrides":overrides}));
        let mut target = make(false, false).project().unwrap().clone();
        target["overrides"] = overrides;
        let target = Lockfile::parse(&target.to_string()).unwrap();
        let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"lib":"1.0.0"}}))]);
        let result = merge(
            &make(false, true),
            &make(true, true),
            &target,
            Some(&MergeContext {
                target: MergeTarget::Theirs,
                manifests: &manifests,
                configurations: [&before, &before, &after],
                configuration: &after,
                patches: &BTreeMap::new(),
                registry: None,
            }),
        );
        let Err(LockfileError::ResolutionRequired { path, .. }) = result else {
            panic!("the original peer range is absent from every input")
        };
        assert_eq!(path, ["packages", "lib@1.0.0", "peerDependencies", "a"]);
    }
}
