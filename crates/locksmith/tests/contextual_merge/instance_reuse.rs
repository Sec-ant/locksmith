use super::{cfg, lock};
use locksmith::{Lockfile, LockfileError, MergeContext, MergeTarget, WorkspaceConfig, merge};
use serde_json::json;
use std::collections::BTreeMap;

#[test]
fn converging_peer_contexts_prefer_the_existing_instance_and_keep_required_usage() {
    for reversed in [false, true] {
        let make = |release: u8, upgraded: bool| {
            let runtime = if upgraded { 2 } else { 1 };
            let first = if upgraded { 2 } else { 1 };
            let second = 2;
            let mut data = json!({
                "lockfileVersion":"9.0",
                "settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
                "overrides":{"runtime":format!("{runtime}.0.0")},
                "importers":{".":{"dependencies":{"wrapper":{"specifier":format!("{release}.0.0"),"version":format!("{release}.0.0")}}}},
                "packages":{
                    format!("wrapper@{release}.0.0"):{"resolution":{"integrity":"sha512-wrapper"}},
                    format!("trigger@{release}.0.0"):{"resolution":{"integrity":"sha512-trigger"}},
                    format!("lib@{release}.0.0"):{"resolution":{"integrity":"sha512-lib"},"peerDependencies":{"a":"*"}},
                    format!("runtime@{runtime}.0.0"):{"resolution":{"integrity":"sha512-runtime"}},
                    "a@1.0.0":{"resolution":{"integrity":"sha512-a1"}},
                    "a@2.0.0":{"resolution":{"integrity":"sha512-a2"}},
                    "util@1.0.0":{"resolution":{"integrity":"sha512-util1"}},
                    "util@2.0.0":{"resolution":{"integrity":"sha512-util2"}}
                },
                "snapshots":{
                    format!("wrapper@{release}.0.0"):{"dependencies":{
                        "a":"2.0.0",
                        "trigger":if upgraded { format!("{release}.0.0(a@2.0.0)") } else { format!("{release}.0.0") },
                        "left":format!("lib@{release}.0.0(a@{first}.0.0)"),
                        "right":format!("lib@{release}.0.0(a@{second}.0.0)")
                    }},
                    "a@1.0.0":{},"a@2.0.0":{},"util@1.0.0":{},"util@2.0.0":{}
                }
            });
            let optional_alias = if reversed { "right" } else { "left" };
            let wrapper = &mut data["snapshots"][format!("wrapper@{release}.0.0")];
            let optional = wrapper["dependencies"]
                .as_object_mut()
                .unwrap()
                .remove(optional_alias)
                .unwrap();
            wrapper["optionalDependencies"] = json!({optional_alias:optional});
            if upgraded {
                data["packages"]["runtime@2.0.0"]["peerDependencies"] = json!({"a":"*"});
                data["snapshots"][format!("trigger@{release}.0.0(a@2.0.0)")] = json!({"dependencies":{"runtime":"2.0.0(a@2.0.0)"},"transitivePeerDependencies":["a"]});
            } else {
                data["snapshots"][format!("trigger@{release}.0.0")] =
                    json!({"dependencies":{"runtime":"1.0.0"}});
            }
            for a in [1, 2] {
                let runtime_ref = if upgraded {
                    format!("2.0.0(a@{a}.0.0)")
                } else {
                    "1.0.0".into()
                };
                let key = format!("lib@{release}.0.0(a@{a}.0.0)");
                data["snapshots"][&key] = json!({"dependencies":{"a":format!("{a}.0.0"),"runtime":runtime_ref,"util":format!("{a}.0.0")}});
                if !upgraded && ((a == 2) == reversed) {
                    data["snapshots"][&key]["optional"] = json!(true);
                }
                data["snapshots"][format!("runtime@{runtime_ref}")] = if upgraded {
                    json!({"dependencies":{"a":format!("{a}.0.0")}})
                } else {
                    json!({})
                };
            }
            Lockfile::parse(&data.to_string()).unwrap()
        };
        let before = cfg(&json!({"overrides":{"runtime":"1.0.0"}}));
        let after = cfg(&json!({"overrides":{"runtime":"2.0.0"}}));
        let manifests = BTreeMap::from([(".".into(), json!({"dependencies":{"wrapper":"2.0.0"}}))]);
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
        let (optional, required) = if reversed {
            ("right", "left")
        } else {
            ("left", "right")
        };
        let wrapper = &data["snapshots"]["wrapper@2.0.0"];
        let expected = "lib@2.0.0(a@2.0.0)";
        assert_eq!(wrapper["dependencies"][required], expected);
        assert_eq!(wrapper["optionalDependencies"][optional], expected);
        assert!(wrapper["dependencies"].get(optional).is_none());
        assert!(wrapper["optionalDependencies"].get(required).is_none());
        let instance = &data["snapshots"]["lib@2.0.0(a@2.0.0)"];
        assert_eq!(instance["dependencies"]["util"], "2.0.0");
        assert_eq!(instance["dependencies"]["runtime"], "2.0.0(a@2.0.0)");
        assert!(instance.get("optional").is_none());
    }
}

#[test]
fn compatible_source_instances_replace_generated_instances_from_older_configuration() {
    for (donor_provider, shared_parent) in [(2, false), (3, false), (2, true)] {
        let make = |wrapper: u8, provider: u8, extended: bool| {
            let mut data = lock(provider, 1, false).project().unwrap().clone();
            let suffix = format!("(a@{provider}.0.0)(b@1.0.0)");
            data["importers"]["."]["dependencies"]
                .as_object_mut()
                .unwrap()
                .remove("lib");
            data["importers"]["."]["dependencies"]["wrapper"] = json!({"specifier":format!("{wrapper}.0.0"),"version":format!("{wrapper}.0.0{suffix}")});
            data["packages"][format!("wrapper@{wrapper}.0.0")] =
                json!({"resolution":{"integrity":"sha512-wrapper"}});
            data["snapshots"][format!("wrapper@{wrapper}.0.0{suffix}")] = json!({"dependencies":{"lib":format!("1.0.0{suffix}")},"transitivePeerDependencies":["a","b"]});
            data["packages"]["a@2.0.0"] = json!({"resolution":{"integrity":"sha512-a"}});
            data["snapshots"]["a@2.0.0"] = json!({});
            if shared_parent {
                data["importers"]["."]["dependencies"]["z-stable"] =
                    json!({"specifier":"1.0.0","version":format!("1.0.0{suffix}")});
                data["packages"]["z-stable@1.0.0"] =
                    json!({"resolution":{"integrity":"sha512-stable"}});
                data["snapshots"][format!("z-stable@1.0.0{suffix}")] = json!({"dependencies":{"lib":format!("1.0.0{suffix}")},"transitivePeerDependencies":["a","b"]});
            }
            if extended {
                data["packageExtensionsChecksum"] = json!("checksum-final");
                data["packages"]["extra@1.0.0"] =
                    json!({"resolution":{"integrity":"sha512-extra"}});
                data["snapshots"]["extra@1.0.0"] = json!({});
                data["snapshots"][format!("lib@1.0.0{suffix}")]["dependencies"]["extra"] =
                    json!("1.0.0");
            }
            Lockfile::parse(&data.to_string()).unwrap()
        };
        let before = WorkspaceConfig::default();
        let after =
            cfg(&json!({"packageExtensions":{"lib@1.0.0":{"dependencies":{"extra":"1.0.0"}}}}));
        let mut manifests = BTreeMap::from([(
            ".".into(),
            json!({"dependencies":{"a":"2.0.0","b":"1.0.0","wrapper":"2.0.0"}}),
        )]);
        if shared_parent {
            manifests.get_mut(".").unwrap()["dependencies"]["z-stable"] = json!("1.0.0");
        }
        let result = merge(
            &make(1, 1, false),
            &make(1, donor_provider, true),
            &make(2, 1, false),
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
            "2.0.0(a@2.0.0)(b@1.0.0)"
        );
        assert_eq!(
            data["snapshots"]["wrapper@2.0.0(a@2.0.0)(b@1.0.0)"]["dependencies"]["lib"],
            "1.0.0(a@2.0.0)(b@1.0.0)"
        );
        assert_eq!(
            data["snapshots"]["lib@1.0.0(a@2.0.0)(b@1.0.0)"]["dependencies"],
            json!({"a":"2.0.0","b":"1.0.0","extra":"1.0.0"})
        );
    }
}

#[test]
fn consumers_converging_to_one_peer_identity_use_target_regular_dependencies() {
    let make = |a, b, runtime, id: &str| {
        let mut data = lock(a, b, false).project().unwrap().clone();
        data["importers"][id] = data["importers"]["."].clone();
        data["importers"]["."] = json!({});
        data["packages"][format!("runtime@{runtime}.0.0")] =
            json!({"resolution":{"integrity":"sha512-runtime"}});
        data["snapshots"][format!("runtime@{runtime}.0.0")] = json!({});
        data["snapshots"][format!("lib@1.0.0(a@{a}.0.0)(b@{b}.0.0)")]["dependencies"]["runtime"] =
            json!(format!("{runtime}.0.0"));
        Lockfile::parse(&data.to_string()).unwrap()
    };
    let base = make(1, 1, 1, "first");
    let ours = make(2, 2, 2, "first");
    let theirs = make(3, 1, 3, "second");
    let manifest = json!({"dependencies":{"a":"3.0.0","b":"2.0.0","lib":"1.0.0"}});
    let manifests = BTreeMap::from([
        (".".into(), json!({})),
        ("first".into(), manifest.clone()),
        ("second".into(), manifest),
    ]);
    let config = json!({});
    let patches = BTreeMap::new();
    let output = merge(
        &base,
        &ours,
        &theirs,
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
        output.project().unwrap()["snapshots"]["lib@1.0.0(a@3.0.0)(b@2.0.0)"]["dependencies"]["runtime"],
        "3.0.0"
    );
    output
        .validate(locksmith::ValidateOptions::default())
        .unwrap();
}

#[test]
fn explicit_peer_deduplication_coalesces_nested_contexts() {
    let importer = json!({"dependencies":{
        "a":{"specifier":"1.0.0","version":"1.0.0"},
        "b":{"specifier":"1.0.0","version":"1.0.0(a@1.0.0)"},
        "c":{"specifier":"1.0.0","version":"1.0.0"},
        "lib":{"specifier":"1.0.0","version":"1.0.0(b@1.0.0)(c@1.0.0)"}
    }});
    let input = Lockfile::parse(
        &json!({
            "lockfileVersion":"9.0",
            "importers":{".":importer,"app":importer},
            "packages":{
                "a@1.0.0":{"resolution":{"integrity":"sha512-a1"}},
                "a@2.0.0":{"resolution":{"integrity":"sha512-a2"}},
                "c@1.0.0":{"resolution":{"integrity":"sha512-c1"}},
                "c@2.0.0":{"resolution":{"integrity":"sha512-c2"}},
                "b@1.0.0":{"resolution":{"integrity":"sha512-b"},"peerDependencies":{"a":"*"}},
                "lib@1.0.0":{"resolution":{"integrity":"sha512-lib"},"peerDependencies":{"b":"*","c":"*"}}
            },
            "snapshots":{
                "a@1.0.0":{},"a@2.0.0":{},
                "c@1.0.0":{},"c@2.0.0":{},
                "b@1.0.0(a@1.0.0)":{"dependencies":{"a":"1.0.0"}},
                "lib@1.0.0(b@1.0.0)(c@1.0.0)":{"dependencies":{"b":"1.0.0(a@1.0.0)","c":"1.0.0"}}
            }
        })
        .to_string(),
    )
    .unwrap();
    let manifests = BTreeMap::from([
        (
            ".".into(),
            json!({"dependencies":{"a":"1.0.0","b":"1.0.0","c":"2.0.0","lib":"1.0.0"}}),
        ),
        (
            "app".into(),
            json!({"dependencies":{"a":"2.0.0","b":"1.0.0","c":"2.0.0","lib":"1.0.0"}}),
        ),
    ]);
    let patches = BTreeMap::new();
    let resolve = |dedupe| {
        let config = cfg(&json!({"dedupePeers":dedupe}));
        merge(
            &input,
            &input,
            &input,
            Some(&MergeContext {
                target: MergeTarget::Theirs,
                manifests: &manifests,
                configurations: [&config; 3],
                configuration: &config,
                patches: &patches,
                registry: None,
            }),
        )
    };
    assert!(matches!(
        resolve(false),
        Err(LockfileError::ResolutionRequired { .. })
    ));
    let output = resolve(true).unwrap();
    output
        .validate(locksmith::ValidateOptions::default())
        .unwrap();
    let result = output.project().unwrap();
    assert_eq!(
        result["importers"]["."]["dependencies"]["lib"]["version"],
        "1.0.0(b@1.0.0)(c@2.0.0)"
    );
    assert_eq!(
        result["snapshots"]["lib@1.0.0(b@1.0.0)(c@2.0.0)"]["dependencies"]["b"],
        "1.0.0(a@1.0.0)"
    );
    assert_eq!(
        result["importers"]["app"]["dependencies"]["lib"]["version"],
        "1.0.0(b@1.0.0)(c@2.0.0)"
    );
    assert_eq!(
        result["importers"]["app"]["dependencies"]["b"]["version"],
        "1.0.0(a@2.0.0)"
    );
}

#[test]
fn converging_instances_prefer_the_source_with_fewer_new_peer_requirements() {
    let make = |release: u8, upgraded: bool| {
        let names = if upgraded {
            "(a@1.0.0)(b@1.0.0)(c@1.0.0)"
        } else {
            "(a@1.0.0)(b@1.0.0)"
        };
        let left = if upgraded { names } else { "(a@1.0.0)" };
        let right = names;
        let mut data = json!({
            "lockfileVersion":"9.0",
            "settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
            "importers":{".":{"dependencies":{
                "wrapper":{"specifier":format!("{release}.0.0"),"version":format!("{release}.0.0{names}")},
                "a":{"specifier":"1.0.0","version":"1.0.0"},
                "b":{"specifier":"1.0.0","version":"1.0.0"},
                "c":{"specifier":"1.0.0","version":"1.0.0"}
            }}},
            "packages":{
                format!("wrapper@{release}.0.0"):{"resolution":{"integrity":"sha512-wrapper"}},
                format!("lib@{release}.0.0"):{"resolution":{"integrity":"sha512-lib"},"peerDependencies":{"a":"*"}},
                "runtime@1.0.0":{"resolution":{"integrity":"sha512-runtime1"}},
                "runtime@2.0.0":{"resolution":{"integrity":"sha512-runtime2"},"peerDependencies":{"b":"*"}},
                "runtime@3.0.0":{"resolution":{"integrity":"sha512-runtime3"},"peerDependencies":{"b":"*","c":"*"}}
            },
            "snapshots":{
                format!("wrapper@{release}.0.0{names}"):{"dependencies":{"left":format!("lib@{release}.0.0{left}"),"right":format!("lib@{release}.0.0{right}")},"transitivePeerDependencies":if upgraded { json!(["a","b","c"]) } else { json!(["a","b"]) }},
                "runtime@1.0.0":{},
                "runtime@2.0.0(b@1.0.0)":{"dependencies":{"b":"1.0.0"}},
                "runtime@3.0.0(b@1.0.0)(c@1.0.0)":{"dependencies":{"b":"1.0.0","c":"1.0.0"}}
            }
        });
        for name in ["a", "b", "c", "util"] {
            for version in [1, 2] {
                data["packages"][format!("{name}@{version}.0.0")] =
                    json!({"resolution":{"integrity":format!("sha512-{name}{version}")}});
                data["snapshots"][format!("{name}@{version}.0.0")] = json!({});
            }
        }
        for (suffix, runtime, util) in [
            (
                left,
                if upgraded {
                    "3.0.0(b@1.0.0)(c@1.0.0)"
                } else {
                    "1.0.0"
                },
                if upgraded { 2 } else { 1 },
            ),
            (
                right,
                if upgraded {
                    "3.0.0(b@1.0.0)(c@1.0.0)"
                } else {
                    "2.0.0(b@1.0.0)"
                },
                2,
            ),
        ] {
            let key = format!("lib@{release}.0.0{suffix}");
            data["snapshots"][&key] = json!({"dependencies":{"a":"1.0.0","runtime":runtime,"util":format!("{util}.0.0")}});
            if suffix.contains("(b@") {
                data["snapshots"][&key]["transitivePeerDependencies"] = if upgraded {
                    json!(["b", "c"])
                } else {
                    json!(["b"])
                };
            }
        }
        if upgraded {
            data["overrides"] = json!({"runtime":"3.0.0"});
        }
        Lockfile::parse(&data.to_string()).unwrap()
    };
    let before = WorkspaceConfig::default();
    let after = cfg(&json!({"overrides":{"runtime":"3.0.0"}}));
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{"wrapper":"2.0.0","a":"2.0.0","b":"2.0.0","c":"2.0.0"}}),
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
    let data = result.project().unwrap();
    let suffix = "(a@2.0.0)(b@2.0.0)(c@2.0.0)";
    for name in ["left", "right"] {
        assert_eq!(
            data["snapshots"][format!("wrapper@2.0.0{suffix}")]["dependencies"][name],
            format!("lib@2.0.0{suffix}")
        );
    }
    assert_eq!(
        data["snapshots"][format!("lib@2.0.0{suffix}")]["dependencies"]["util"],
        "2.0.0"
    );
    result
        .validate(locksmith::ValidateOptions::default())
        .unwrap();
}

#[test]
fn converging_instances_preserve_the_closest_existing_provider_versions() {
    let make = |release: u8, upgraded: bool| {
        let runtime = if upgraded { 2 } else { 1 };
        let mut data = json!({
            "lockfileVersion":"9.0",
            "settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
            "overrides":{"runtime":format!("{runtime}.0.0")},
            "importers":{".":{}}, "packages":{}, "snapshots":{}
        });
        for a in [1, 2] {
            let suffix = format!("(a@{a}.0.0){}", if upgraded { "(b@1.0.0)" } else { "" });
            data["importers"][format!("apps/{a}")] = json!({"dependencies":{
                "lib":{"specifier":format!("{release}.0.0"),"version":format!("{release}.0.0{suffix}")},
                "a":{"specifier":format!("{a}.0.0"),"version":format!("{a}.0.0")},
                "b":{"specifier":"1.0.0","version":"1.0.0"}
            }});
            data["packages"][format!("lib@{release}.0.0")] =
                json!({"resolution":{"integrity":"sha512-lib"},"peerDependencies":{"a":"*"}});
            let key = format!("lib@{release}.0.0{suffix}");
            data["snapshots"][&key] = json!({"dependencies":{
                "a":format!("{a}.0.0"), "util":format!("{a}.0.0"),
                "runtime":format!("{runtime}.0.0{}",if upgraded { "(b@1.0.0)" } else { "" })
            }});
            if upgraded {
                data["snapshots"][&key]["transitivePeerDependencies"] = json!(["b"]);
            }
            for name in ["a", "b", "util"] {
                data["packages"][format!("{name}@{a}.0.0")] =
                    json!({"resolution":{"integrity":format!("sha512-{name}{a}")}});
                data["snapshots"][format!("{name}@{a}.0.0")] = json!({});
            }
        }
        data["packages"][format!("runtime@{runtime}.0.0")] =
            json!({"resolution":{"integrity":format!("sha512-runtime{runtime}")}});
        if upgraded {
            data["packages"]["runtime@2.0.0"]["peerDependencies"] = json!({"b":"*"});
            data["snapshots"]["runtime@2.0.0(b@1.0.0)"] = json!({"dependencies":{"b":"1.0.0"}});
        } else {
            data["snapshots"]["runtime@1.0.0"] = json!({});
        }
        Lockfile::parse(&data.to_string()).unwrap()
    };
    let before = cfg(&json!({"overrides":{"runtime":"1.0.0"}}));
    let after = cfg(&json!({"overrides":{"runtime":"2.0.0"}}));
    let mut manifests: BTreeMap<_, _> = [1, 2]
        .into_iter()
        .map(|id| {
            (
                format!("apps/{id}"),
                json!({"dependencies":{"lib":"2.0.0","a":"2.0.0","b":"2.0.0"}}),
            )
        })
        .collect();
    manifests.insert(".".into(), json!({}));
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
    let data = result.project().unwrap();
    for id in [1, 2] {
        assert_eq!(
            data["importers"][format!("apps/{id}")]["dependencies"]["lib"]["version"],
            "2.0.0(a@2.0.0)(b@2.0.0)"
        );
    }
    assert_eq!(
        data["snapshots"]["lib@2.0.0(a@2.0.0)(b@2.0.0)"]["dependencies"]["util"],
        "2.0.0"
    );
    result
        .validate(locksmith::ValidateOptions::default())
        .unwrap();
}

#[test]
fn cyclic_peers_keep_their_back_edges_short_and_their_shared_provider_qualified() {
    let make = |adapter: &str, engine: &str| {
        let platform = format!("1.0.0(engine@{engine})");
        let adapter_id = format!("{adapter}(platform@{platform})(runner@1.0.0)");
        let runner_id = format!("1.0.0(adapter@{adapter})(platform@{platform})");
        let doc = json!({
            "lockfileVersion":"9.0", "settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
            "importers":{".":{"dependencies":{
                "engine":{"specifier":"*","version":engine}, "platform":{"specifier":"*","version":platform},
                "adapter":{"specifier":"*","version":adapter_id}, "runner":{"specifier":"*","version":runner_id}
            }}},
            "packages":{
                format!("engine@{engine}"):{"resolution":{"integrity":"sha512-engine"}},
                "platform@1.0.0":{"resolution":{"integrity":"sha512-platform"},"peerDependencies":{"engine":"*"}},
                format!("adapter@{adapter}"):{"resolution":{"integrity":"sha512-adapter"},"peerDependencies":{"platform":"*","runner":"*"}},
                "runner@1.0.0":{"resolution":{"integrity":"sha512-runner"},"peerDependencies":{"adapter":"*","platform":"*"}}
            },
            "snapshots":{
                format!("engine@{engine}"): {},
                format!("platform@{platform}"): {"dependencies":{"engine":engine}},
                format!("adapter@{adapter_id}"): {"dependencies":{"platform":platform,"runner":runner_id}},
                format!("runner@{runner_id}"): {"dependencies":{"adapter":adapter_id,"platform":platform}}
            }
        });
        Lockfile::parse(&doc.to_string()).unwrap()
    };
    let config = WorkspaceConfig::default();
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{
            "adapter":"2.0.0","engine":"2.0.0","platform":"*","runner":"*"
        }}),
    )]);
    let result = merge(
        &make("1.0.0", "1.0.0"),
        &make("2.0.0", "1.0.0"),
        &make("1.0.0", "2.0.0"),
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
    let doc = result.project().unwrap();
    let adapter = "2.0.0(platform@1.0.0(engine@2.0.0))(runner@1.0.0)";
    let runner = "1.0.0(adapter@2.0.0)(platform@1.0.0(engine@2.0.0))";
    assert_eq!(
        doc["importers"]["."]["dependencies"]["adapter"]["version"],
        adapter
    );
    assert_eq!(
        doc["snapshots"][format!("adapter@{adapter}")]["dependencies"]["runner"],
        runner
    );
    assert_eq!(
        doc["snapshots"][format!("runner@{runner}")]["dependencies"]["adapter"],
        adapter
    );
    result
        .validate(locksmith::ValidateOptions::default())
        .unwrap();
}

#[test]
fn merged_workspaces_share_a_peer_cycle_after_selecting_the_same_provider() {
    let input = |adapter: &str, engines: [&str; 2]| {
        let mut doc = json!({
            "lockfileVersion": "9.0", "importers": {}, "snapshots": {},
            "packages": {
                format!("adapter@{adapter}"): {
                    "resolution": {"integrity": format!("sha512-adapter-{adapter}")},
                    "peerDependencies": {"engine": "*", "runner": "*"}
                },
                "runner@1.0.0": {
                    "resolution": {"integrity": "sha512-runner"},
                    "peerDependencies": {"adapter": "*", "engine": "*"}
                },
                "bundle@1.0.0": {"resolution": {"integrity": "sha512-bundle"}}
            }
        });
        for (workspace, engine) in [".", "app"].into_iter().zip(engines) {
            let adapter_ref = format!("{adapter}(engine@{engine})(runner@1.0.0)");
            let runner = format!("1.0.0(adapter@{adapter})(engine@{engine})");
            let bundle = format!("1.0.0(engine@{engine})");
            doc["importers"][workspace] = json!({"dependencies": {
                "adapter": {"specifier": adapter, "version": adapter_ref},
                "bundle": {"specifier": "1.0.0", "version": bundle},
                "engine": {"specifier": engine, "version": engine},
                "runner": {"specifier": "1.0.0", "version": runner}
            }});
            doc["packages"][format!("engine@{engine}")] =
                json!({"resolution": {"integrity": format!("sha512-engine-{engine}")}});
            let snapshots = &mut doc["snapshots"];
            snapshots[format!("engine@{engine}")] = json!({});
            snapshots[format!("bundle@{bundle}")] = json!({
                "dependencies": {"adapter": adapter_ref, "runner": runner},
                "transitivePeerDependencies": ["engine"]
            });
            snapshots[format!("adapter@{adapter_ref}")] =
                json!({"dependencies": {"engine": engine, "runner": runner}});
            snapshots[format!("runner@{runner}")] =
                json!({"dependencies": {"adapter": adapter_ref, "engine": engine}});
        }
        Lockfile::parse(&doc.to_string()).unwrap()
    };
    // One branch upgrades the adapter. The other selects the same engine in
    // both workspaces. The bundle still needs both sides of their peer cycle.
    let base = input("1.0.0", ["1.0.0", "3.0.0"]);
    let new_adapter = input("2.0.0", ["1.0.0", "3.0.0"]);
    let shared_engine = input("1.0.0", ["2.0.0"; 2]);
    let manifest = json!({"dependencies": {
        "adapter": "2.0.0", "bundle": "1.0.0", "engine": "2.0.0", "runner": "1.0.0"
    }});
    let manifests = [".", "app"]
        .map(|id| (id.to_owned(), manifest.clone()))
        .into();
    let config = WorkspaceConfig::default();
    let merged = merge(
        &base,
        &new_adapter,
        &shared_engine,
        Some(&MergeContext {
            target: MergeTarget::Ours,
            manifests: &manifests,
            configuration: &config,
            configurations: [&config; 3],
            patches: &BTreeMap::new(),
            registry: None,
        }),
    )
    .unwrap();

    let doc = merged.project().unwrap();
    for workspace in [".", "app"] {
        let deps = &doc["importers"][workspace]["dependencies"];
        let pin = |name: &str| deps[name]["version"].as_str().unwrap();
        let edges = |name: &str| &doc["snapshots"][format!("{name}@{}", pin(name))]["dependencies"];
        assert_eq!(pin("engine"), "2.0.0");
        assert_eq!(pin("adapter").split('(').next(), Some("2.0.0"));
        assert_eq!(edges("bundle")["adapter"], pin("adapter"));
        assert_eq!(edges("bundle")["runner"], pin("runner"));
        assert_eq!(edges("adapter")["engine"], pin("engine"));
        assert_eq!(edges("runner")["engine"], pin("engine"));
        assert_eq!(edges("adapter")["runner"], pin("runner"));
        assert_eq!(edges("runner")["adapter"], pin("adapter"));
    }
}
