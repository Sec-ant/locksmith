use super::{cfg, lock};
use locksmith::{Lockfile, MergeContext, MergeTarget, WorkspaceConfig, merge};
use serde_json::json;
use std::collections::BTreeMap;

#[test]
fn a_peer_consumer_keeps_its_original_pin_when_an_alias_returns_to_its_locked_scope() {
    let input = |host: u8, plugin: u8, aliased: bool| {
        let host = format!("{host}.0.0");
        let real = format!("1.0.0(host@{host})");
        let plugin_version = format!("{plugin}.0.0");
        let consumer = format!("{plugin_version}(real@{real})");
        let (name, specifier, provider) = if aliased {
            ("compat", "npm:real@1.0.0", format!("real@{real}"))
        } else {
            ("real", "1.0.0", real.clone())
        };
        let doc = json!({
            "lockfileVersion":"9.0",
            "settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
            "importers":{".":{"dependencies":{
                "host":{"specifier":host,"version":host},
                name:{"specifier":specifier,"version":provider},
                "plugin":{"specifier":plugin_version,"version":consumer}
            }}},
            "packages":{
                format!("host@{host}"):{"resolution":{"integrity":"sha512-host"}},
                "real@1.0.0":{"resolution":{"integrity":"sha512-real"},"peerDependencies":{"host":"*"}},
                format!("plugin@{plugin_version}"):{"resolution":{"integrity":"sha512-plugin"},"peerDependencies":{"real":"*"}}
            },
            "snapshots":{
                format!("host@{host}"): {},
                format!("real@{real}"):{"dependencies":{"host":host}},
                format!("plugin@{consumer}"):{"dependencies":{"real":real}}
            }
        });
        Lockfile::parse(&doc.to_string()).unwrap()
    };
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{"host":"1.0.0","compat":"npm:real@1.0.0","plugin":"2.0.0"}}),
    )]);
    let config = WorkspaceConfig::default();
    let result = merge(
        &input(1, 1, false),
        &input(2, 1, true),
        &input(1, 2, false),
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
    result
        .validate(locksmith::ValidateOptions::default())
        .unwrap();
    let deps = &result.project().unwrap()["importers"]["."]["dependencies"];
    assert_eq!(deps["compat"]["version"], "real@1.0.0(host@1.0.0)");
    assert_eq!(deps["plugin"]["version"], "2.0.0(real@1.0.0(host@1.0.0))");
}

#[test]
fn a_peer_consumer_keeps_its_providers_repaired_dependency_context() {
    let make = |lib: u8, runtime: u8| {
        let provider = if runtime == 2 {
            "1.0.0(a@1.0.0)"
        } else {
            "1.0.0"
        };
        let mut data = json!({
            "lockfileVersion":"9.0",
            "settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
            "importers":{".":{"dependencies":{
                "lib":{"specifier":format!("{lib}.0.0"),"version":format!("{lib}.0.0(runtime@{provider})")},
                "a":{"specifier":"1.0.0","version":"1.0.0"}
            }}},
            "packages":{
                format!("lib@{lib}.0.0"):{"resolution":{"integrity":"sha512-lib"},"peerDependencies":{"runtime":"*"}},
                "runtime@1.0.0":{"resolution":{"integrity":"sha512-runtime"}},
                "a@1.0.0":{"resolution":{"integrity":"sha512-a"}}
            },
            "snapshots":{
                format!("lib@{lib}.0.0(runtime@{provider})"):{"dependencies":{"runtime":provider}},
                format!("runtime@{provider}"):{},
                "a@1.0.0":{}
            }
        });
        if runtime == 2 {
            data["packageExtensionsChecksum"] = json!("checksum-final");
            data["packages"]["runtime@1.0.0"]["peerDependencies"] = json!({"a":"*"});
            data["snapshots"]["runtime@1.0.0(a@1.0.0)"] = json!({"dependencies":{"a":"1.0.0"}});
        }
        Lockfile::parse(&data.to_string()).unwrap()
    };
    let before = WorkspaceConfig::default();
    let after = cfg(&json!({"packageExtensions":{"runtime@1.0.0":{"peerDependencies":{"a":"*"}}}}));
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{"lib":"2.0.0","a":"1.0.0"}}),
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
        data["importers"]["."]["dependencies"]["lib"]["version"],
        "2.0.0(runtime@1.0.0(a@1.0.0))"
    );
    assert_eq!(
        data["snapshots"]["lib@2.0.0(runtime@1.0.0(a@1.0.0))"]["dependencies"]["runtime"],
        "1.0.0(a@1.0.0)"
    );
}

#[test]
fn new_peer_providers_preserve_or_rebind_their_nested_contexts() {
    let make = |wrapper: u8, upgraded: bool| {
        let runtime = if upgraded { 2 } else { 1 };
        let suffix = if upgraded { "(b@1.0.0)" } else { "" };
        let mut data = json!({
            "lockfileVersion":"9.0",
            "settings":{"autoInstallPeers":true,"dedupePeers":true,"excludeLinksFromLockfile":false},
            "overrides":{"runtime":format!("{runtime}.0.0")},
            "importers":{".":{"dependencies":{
                "wrapper":{"specifier":format!("{wrapper}.0.0"),"version":format!("{wrapper}.0.0{suffix}")},
                "c":{"specifier":"1.0.0","version":"1.0.0(d@1.0.0)"},
                "d":{"specifier":"1.0.0","version":"1.0.0"}
            }}},
            "packages":{
                format!("wrapper@{wrapper}.0.0"):{"resolution":{"integrity":"sha512-wrapper"}},
                format!("runtime@{runtime}.0.0"):{"resolution":{"integrity":"sha512-runtime"}},
                "c@1.0.0":{"resolution":{"integrity":"sha512-c"},"peerDependencies":{"d":"*"}},
                "d@1.0.0":{"resolution":{"integrity":"sha512-d"}}
            },
            "snapshots":{
                format!("wrapper@{wrapper}.0.0{suffix}"):{"dependencies":{"runtime":format!("{runtime}.0.0{suffix}")}},
                format!("runtime@{runtime}.0.0{suffix}"):{},
                "c@1.0.0(d@1.0.0)":{"dependencies":{"d":"1.0.0"}},
                "d@1.0.0":{}
            }
        });
        data["packages"]["c@2.0.0"] = data["packages"]["c@1.0.0"].clone();
        data["snapshots"]["c@2.0.0(d@1.0.0)"] = data["snapshots"]["c@1.0.0(d@1.0.0)"].clone();
        if upgraded {
            data["snapshots"][format!("wrapper@{wrapper}.0.0{suffix}")]["transitivePeerDependencies"] =
                json!(["b"]);
            data["packages"]["runtime@2.0.0"]["peerDependencies"] = json!({"b":"*"});
            data["snapshots"]["runtime@2.0.0(b@1.0.0)"] =
                json!({"dependencies":{"b":"1.0.0(c@1.0.0)"}});
            data["packages"]["b@1.0.0"] = json!({"resolution":{"integrity":"sha512-b"}});
            data["packages"]["leaf@1.0.0"] =
                json!({"resolution":{"integrity":"sha512-leaf"},"peerDependencies":{"c":"*"}});
            data["snapshots"]["b@1.0.0(c@1.0.0)"] = json!({"dependencies":{"leaf":"1.0.0(c@1.0.0)"},"transitivePeerDependencies":["c"]});
            data["snapshots"]["leaf@1.0.0(c@1.0.0)"] =
                json!({"dependencies":{"c":"1.0.0(d@1.0.0)"}});
        }
        Lockfile::parse(&data.to_string()).unwrap()
    };
    let before = cfg(&json!({"overrides":{"runtime":"1.0.0"},"dedupePeers":true}));
    let after = cfg(&json!({"overrides":{"runtime":"2.0.0"},"dedupePeers":true}));
    for c in [1, 2] {
        let manifests = BTreeMap::from([(
            ".".into(),
            json!({"dependencies":{"wrapper":"2.0.0","c":format!("{c}.0.0"),"d":"1.0.0"}}),
        )]);
        let output = merge(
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
        output
            .validate(locksmith::ValidateOptions::default())
            .unwrap();
        let data = output.project().unwrap();
        assert_eq!(
            data["snapshots"]["runtime@2.0.0(b@1.0.0)"]["dependencies"]["b"],
            format!("1.0.0(c@{c}.0.0)")
        );
        assert_eq!(
            data["snapshots"][format!("leaf@1.0.0(c@{c}.0.0)")]["dependencies"]["c"],
            format!("{c}.0.0(d@1.0.0)")
        );
    }
    let nested = |wrapper, upgraded| {
        let mut data = make(wrapper, upgraded).project().unwrap().clone();
        data["settings"]["dedupePeers"] = json!(false);
        Lockfile::parse(
            &data
                .to_string()
                .replace("(c@1.0.0)", "(c@1.0.0(d@1.0.0))")
                .replace("(b@1.0.0)", "(b@1.0.0(c@1.0.0(d@1.0.0)))"),
        )
        .unwrap()
    };
    let before = cfg(&json!({"overrides":{"runtime":"1.0.0"}}));
    let after = cfg(&json!({"overrides":{"runtime":"2.0.0"}}));
    let manifests = BTreeMap::from([
        (
            ".".into(),
            json!({"dependencies":{"wrapper":"2.0.0","c":"1.0.0","d":"1.0.0"}}),
        ),
        (
            "app".into(),
            json!({"dependencies":{"wrapper":"2.0.0","c":"2.0.0","d":"1.0.0"}}),
        ),
    ]);
    let output = merge(
        &nested(1, false),
        &nested(1, true),
        &nested(2, false),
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
    output
        .validate(locksmith::ValidateOptions::default())
        .unwrap();
    let data = output.project().unwrap();
    for (id, c) in [(".", 1), ("app", 2)] {
        let suffix = format!("(b@1.0.0(c@{c}.0.0(d@1.0.0)))");
        assert_eq!(
            data["importers"][id]["dependencies"]["wrapper"]["version"],
            format!("2.0.0{suffix}")
        );
        assert_eq!(
            data["snapshots"][format!("runtime@2.0.0{suffix}")]["dependencies"]["b"],
            format!("1.0.0(c@{c}.0.0(d@1.0.0))")
        );
    }
}

#[test]
fn shared_peer_instances_rebind_independently_across_workspace_roots() {
    let make = |app_a: u8, wrapper: bool| {
        let mut data = lock(app_a, 1, false).project().unwrap().clone();
        for a in 1..=3 {
            data["packages"][format!("a@{a}.0.0")] =
                json!({"resolution":{"integrity":format!("sha512-a{a}")}});
            data["snapshots"][format!("a@{a}.0.0")] = json!({});
        }
        data["importers"]["app"] = json!({"dependencies":{
            "a":{"specifier":"*","version":format!("{app_a}.0.0")},
            "b":{"specifier":"1.0.0","version":"1.0.0"}
        }});
        if wrapper {
            data["packages"]["wrapper@1.0.0"] =
                json!({"resolution":{"integrity":"sha512-wrapper"}});
            data["snapshots"]["wrapper@1.0.0(a@2.0.0)(b@1.0.0)"] = json!({
                "dependencies":{"lib":"1.0.0(a@2.0.0)(b@1.0.0)"},
                "transitivePeerDependencies":["a","b"]
            });
            data["importers"]["app"]["dependencies"]["wrapper"] =
                json!({"specifier":"1.0.0","version":"1.0.0(a@2.0.0)(b@1.0.0)"});
        }
        Lockfile::parse(&data.to_string()).unwrap()
    };
    let base = make(1, false);
    let ours = make(2, true);
    let theirs = make(1, false);
    let manifests = BTreeMap::from([
        (
            ".".into(),
            json!({"dependencies":{"a":"2.0.0","b":"1.0.0","lib":"1.0.0"}}),
        ),
        (
            "app".into(),
            json!({"dependencies":{"a":"3.0.0","b":"1.0.0","wrapper":"1.0.0"}}),
        ),
    ]);
    let config = WorkspaceConfig::default();
    let output = merge(
        &base,
        &ours,
        &theirs,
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
    output
        .validate(locksmith::ValidateOptions::default())
        .unwrap();
    let data = output.project().unwrap();
    assert_eq!(
        data["importers"]["."]["dependencies"]["lib"]["version"],
        "1.0.0(a@2.0.0)(b@1.0.0)"
    );
    assert_eq!(
        data["importers"]["app"]["dependencies"]["wrapper"]["version"],
        "1.0.0(a@3.0.0)(b@1.0.0)"
    );
    assert_eq!(
        data["snapshots"]["wrapper@1.0.0(a@3.0.0)(b@1.0.0)"]["dependencies"]["lib"],
        "1.0.0(a@3.0.0)(b@1.0.0)"
    );
}

#[test]
fn a_new_consumer_rebinds_borrowed_instances_to_its_workspace_root() {
    let mut data = lock(2, 1, false).project().unwrap().clone();
    data["importers"]["old"] = data["importers"]["."].clone();
    data["importers"]["."] = json!({"dependencies":{"a":{"specifier":"1.0.0","version":"1.0.0"},"b":{"specifier":"1.0.0","version":"1.0.0"}}});
    data["packages"]["a@1.0.0"] = json!({"resolution":{"integrity":"sha512-a"}});
    data["snapshots"]["a@1.0.0"] = json!({});
    let input = Lockfile::parse(&data.to_string()).unwrap();
    let manifests = BTreeMap::from([
        (
            ".".into(),
            json!({"dependencies":{"a":"1.0.0","b":"1.0.0"}}),
        ),
        ("new".into(), json!({"dependencies":{"lib":"1.0.0"}})),
    ]);
    let config = json!({});
    let patches = BTreeMap::new();
    let output = merge(
        &input,
        &input,
        &input,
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
        output.project().unwrap()["importers"]["new"]["dependencies"]["lib"]["version"],
        "1.0.0(a@1.0.0)(b@1.0.0)"
    );
}

#[test]
fn new_transitive_peer_releases_preserve_independent_descendant_contexts() {
    use sha2::{Digest, Sha256};
    let digest: String = Sha256::digest(b"b@1.0.0")[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let suffix = format!("({digest})");
    let make = |release: u8, upgraded: bool| {
        let runtime = if upgraded { "2.0.0" } else { "1.0.0" };
        let context = if upgraded { suffix.as_str() } else { "" };
        let mut data = json!({
            "lockfileVersion":"9.0",
            "settings":{"autoInstallPeers":true,"dedupePeers":true,"excludeLinksFromLockfile":false},
            "overrides":{"runtime":runtime},
            "importers":{".":{"dependencies":{
                "wrapper":{"specifier":format!("{release}.0.0"),"version":format!("{release}.0.0{context}")},
                "c":{"specifier":"2.0.0","version":"2.0.0"}
            }}},
            "packages":{
                format!("wrapper@{release}.0.0"):{"resolution":{"integrity":"sha512-wrapper"}},
                format!("runtime@{runtime}"):{"resolution":{"integrity":"sha512-runtime"}},
                "c@2.0.0":{"resolution":{"integrity":"sha512-c2"}}
            },
            "snapshots":{
                format!("wrapper@{release}.0.0{context}"):{"dependencies":{"runtime":format!("{runtime}{context}")}},
                format!("runtime@{runtime}{context}"):{},
                "c@2.0.0":{}
            }
        });
        if upgraded {
            for name in ["wrapper", "runtime"] {
                let version = if name == "wrapper" { release } else { 2 };
                data["snapshots"][format!("{name}@{version}.0.0{context}")]["transitivePeerDependencies"] =
                    json!(["b"]);
            }
            data["packages"]["b@1.0.0"] =
                json!({"resolution":{"integrity":"sha512-b"},"peerDependencies":{"c":"*"}});
            data["packages"]["c@1.0.0"] = json!({"resolution":{"integrity":"sha512-c1"}});
            data["snapshots"]["c@1.0.0"] = json!({});
            for (name, c) in [("left", 1), ("right", 2)] {
                data["packages"][format!("{name}@1.0.0")] = json!({"resolution":{"integrity":format!("sha512-{name}")},"peerDependencies":{"b":"*"}});
                data["snapshots"][format!("runtime@2.0.0{context}")]["dependencies"][name] =
                    json!("1.0.0(b@1.0.0)");
                data["snapshots"][format!("{name}@1.0.0(b@1.0.0)")] =
                    json!({"dependencies":{"b":format!("1.0.0(c@{c}.0.0)")}});
                data["snapshots"][format!("b@1.0.0(c@{c}.0.0)")] =
                    json!({"dependencies":{"c":format!("{c}.0.0")}});
            }
        }
        Lockfile::parse(&data.to_string()).unwrap()
    };
    let base = make(1, false);
    let ours = make(1, true);
    let theirs = make(2, false);
    let before = cfg(&json!({"overrides":{"runtime":"1.0.0"},"dedupePeers":true}));
    let after = cfg(&json!({"overrides":{"runtime":"2.0.0"},"dedupePeers":true}));
    for root_provider in [true, false] {
        let mut manifests = BTreeMap::from([(
            ".".into(),
            json!({"dependencies":{"wrapper":"2.0.0","c":"2.0.0"}}),
        )]);
        if !root_provider {
            manifests.get_mut(".").unwrap()["dependencies"]
                .as_object_mut()
                .unwrap()
                .remove("c");
        }
        let output = merge(
            &base,
            &ours,
            &theirs,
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
        output
            .validate(locksmith::ValidateOptions::default())
            .unwrap();
        let data = output.project().unwrap();
        assert_eq!(
            data["importers"]["."]["dependencies"]["wrapper"]["version"],
            "2.0.0(b@1.0.0)"
        );
        assert_eq!(
            data["snapshots"]["wrapper@2.0.0(b@1.0.0)"]["dependencies"]["runtime"],
            format!("2.0.0{suffix}")
        );
        for (name, c) in [("left", 1), ("right", 2)] {
            assert_eq!(
                data["snapshots"][format!("{name}@1.0.0(b@1.0.0)")]["dependencies"]["b"],
                format!("1.0.0(c@{c}.0.0)")
            );
        }
    }
}

#[test]
fn added_local_providers_retire_only_obsolete_ancestor_peer_bindings() {
    for other_consumer in [false, true] {
        let before = WorkspaceConfig::default();
        let after = cfg(&json!({"packageExtensions":{"lib@1":{"dependencies":{"a":"2.0.0"}}}}));
        let mut data = json!({
            "lockfileVersion":"9.0","settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
            "importers":{".":{"dependencies":{"wrapper":{"specifier":"1.0.0","version":"1.0.0(a@1.0.0)"},"a":{"specifier":"1.0.0","version":"1.0.0"}}}},
            "packages":{"wrapper@1.0.0":{"resolution":{"integrity":"sha512-wrapper"}},"lib@1.0.0":{"resolution":{"integrity":"sha512-lib"}},"consumer@1.0.0":{"resolution":{"integrity":"sha512-consumer"},"peerDependencies":{"a":"*"}},"a@1.0.0":{"resolution":{"integrity":"sha512-a1"}}},
            "snapshots":{"wrapper@1.0.0(a@1.0.0)":{"dependencies":{"lib":"1.0.0(a@1.0.0)"},"transitivePeerDependencies":["a"]},"lib@1.0.0(a@1.0.0)":{"dependencies":{"consumer":"1.0.0(a@1.0.0)"},"transitivePeerDependencies":["a"]},"consumer@1.0.0(a@1.0.0)":{"dependencies":{"a":"1.0.0"}},"a@1.0.0":{}}
        });
        if other_consumer {
            data["snapshots"]["wrapper@1.0.0(a@1.0.0)"]["dependencies"]["consumer"] =
                json!("1.0.0(a@1.0.0)");
        }
        let source = Lockfile::parse(&data.to_string()).unwrap();
        let donor=Lockfile::parse(&json!({
            "lockfileVersion":"9.0","settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},"packageExtensionsChecksum":"sha256-extended",
            "importers":{".":{"dependencies":{"a":{"specifier":"2.0.0","version":"2.0.0"}}}},
            "packages":{"a@2.0.0":{"resolution":{"integrity":"sha512-a2"}}},"snapshots":{"a@2.0.0":{}}
        }).to_string()).unwrap();
        let manifests = BTreeMap::from([(
            ".".into(),
            json!({"dependencies":{"wrapper":"1.0.0","a":"1.0.0"}}),
        )]);
        let output = merge(
            &source,
            &source,
            &donor,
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
        let doc = output.project().unwrap();
        let wrapper = if other_consumer {
            "1.0.0(a@1.0.0)"
        } else {
            "1.0.0"
        };
        assert_eq!(
            doc["importers"]["."]["dependencies"]["wrapper"]["version"],
            wrapper
        );
        assert_eq!(
            doc["snapshots"][format!("wrapper@{wrapper}")]["dependencies"]["lib"],
            "1.0.0"
        );
        assert_eq!(
            doc["snapshots"]["lib@1.0.0"]["dependencies"],
            json!({"a":"2.0.0","consumer":"1.0.0(a@2.0.0)"})
        );
        assert!(
            doc["snapshots"]["lib@1.0.0"]
                .get("transitivePeerDependencies")
                .is_none()
        );
        if other_consumer {
            assert_eq!(
                doc["snapshots"][format!("wrapper@{wrapper}")]["dependencies"]["consumer"],
                "1.0.0(a@1.0.0)"
            );
        }
        output
            .validate(locksmith::ValidateOptions::default())
            .unwrap();
    }
}
