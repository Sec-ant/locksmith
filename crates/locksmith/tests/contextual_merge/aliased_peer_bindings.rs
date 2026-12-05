use super::{cfg, lock};
use locksmith::{Lockfile, LockfileError, MergeContext, MergeTarget, Value, merge};
use serde_json::json;
use std::collections::BTreeMap;

#[test]
fn aliased_peer_providers_update_both_identity_and_dependency_edge() {
    let make = |a: u8, b: u8| {
        let raw = lock(a, b, false)
            .project()
            .unwrap()
            .to_string()
            .replace("a@", "real-a@");
        let mut data: Value = serde_json::from_str(&raw).unwrap();
        data["importers"]["."]["dependencies"]["a"] =
            json!({"specifier":"npm:real-a@*","version":format!("real-a@{a}.0.0")});
        data["snapshots"][format!("lib@1.0.0(real-a@{a}.0.0)(b@{b}.0.0)")]["dependencies"]["a"] =
            json!(format!("real-a@{a}.0.0"));
        Lockfile::parse(&data.to_string()).unwrap()
    };
    let base = make(1, 1);
    let ours = make(2, 1);
    let theirs = make(1, 2);
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{"a":"npm:real-a@2.0.0","b":"2.0.0","lib":"1.0.0"}}),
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
    let doc = output.project().unwrap();
    let reference = doc["importers"]["."]["dependencies"]["lib"]["version"]
        .as_str()
        .unwrap();
    assert!(reference.contains("(real-a@2.0.0)"), "{reference}");
    assert!(reference.contains("(b@2.0.0)"), "{reference}");
    assert_eq!(
        doc["snapshots"][format!("lib@{reference}")]["dependencies"]["a"],
        "real-a@2.0.0"
    );
}

#[test]
fn distinct_aliases_of_one_peer_package_keep_independent_bindings() {
    use sha2::{Digest, Sha256};
    for hashed in [false, true] {
        for wrapped in [false, true] {
            let suffix = |real, alias| {
                let mut ids = [format!("real@{real}.0.0"), format!("real@{alias}.0.0")];
                ids.sort();
                let text = ids.join(")(");
                let text = if hashed {
                    Sha256::digest(text.as_bytes())[..16]
                        .iter()
                        .map(|b| format!("{b:02x}"))
                        .collect()
                } else {
                    text
                };
                format!("({text})")
            };
            let make = |real, alias| {
                let peer_suffix = suffix(real, alias);
                let mut data = json!({"lockfileVersion":"9.0", "settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
                    "importers":{".":{"dependencies":{
                        "real":{"specifier":"*","version":format!("{real}.0.0")},
                        "alias":{"specifier":"npm:real@*","version":format!("real@{alias}.0.0")},
                        "lib":{"specifier":"1.0.0","version":format!("1.0.0{peer_suffix}")}
                    }}},
                    "packages":{"lib@1.0.0":{"resolution":{"integrity":"sha512-lib"},"peerDependencies":{"real":"*","alias":"*"}}},
                    "snapshots":{format!("lib@1.0.0{peer_suffix}"):{"dependencies":{"real":format!("{real}.0.0"),"alias":format!("real@{alias}.0.0")}}}
                });
                for version in [real, alias] {
                    data["packages"][format!("real@{version}.0.0")] =
                        json!({"resolution":{"integrity":format!("sha512-real-{version}")}});
                    data["snapshots"][format!("real@{version}.0.0")] = json!({});
                }
                if wrapped {
                    data["packages"]["wrapper@1.0.0"] =
                        json!({"resolution":{"integrity":"sha512-wrapper"}});
                    data["snapshots"][format!("wrapper@1.0.0{peer_suffix}")] = json!({"dependencies":{"lib":format!("1.0.0{peer_suffix}")},"transitivePeerDependencies":["alias","real"]});
                    let dependency = data["importers"]["."]["dependencies"]
                        .as_object_mut()
                        .unwrap()
                        .remove("lib")
                        .unwrap();
                    data["importers"]["."]["dependencies"]["wrapper"] = dependency;
                }
                Lockfile::parse(&data.to_string()).unwrap()
            };
            let root = if wrapped { "wrapper" } else { "lib" };
            let manifests = BTreeMap::from([(
                ".".into(),
                json!({"dependencies":{"real":"4.0.0","alias":"npm:real@5.0.0",root:"1.0.0"}}),
            )]);
            let config = cfg(&json!({}));
            let patches = BTreeMap::new();
            // Both providers initially resolve the same release. The branches
            // then update the real name and its alias independently.
            let output = merge(
                &make(1, 1),
                &make(4, 1),
                &make(1, 5),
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
            output
                .validate(locksmith::ValidateOptions::default())
                .unwrap();
            let data = output.project().unwrap();
            assert_eq!(
                data["importers"]["."]["dependencies"][root]["version"],
                format!("1.0.0{}", suffix(4, 5))
            );
            let body = &data["snapshots"][format!("lib@1.0.0{}", suffix(4, 5))];
            assert_eq!(body["dependencies"]["real"], "4.0.0");
            assert_eq!(body["dependencies"]["alias"], "real@5.0.0");
        }
    }
}

#[test]
fn a_local_provider_replaces_an_inherited_alias_by_its_declared_peer_name() {
    let input = Lockfile::parse(&json!({
        "lockfileVersion":"9.0",
        "importers":{
            ".":{"dependencies":{"compiler":{"specifier":"npm:compiler-next@1.0.0","version":"compiler-next@1.0.0"}}},
            "app":{"dependencies":{"tool":{"specifier":"1.0.0","version":"1.0.0(compiler-next@1.0.0)"}}},
            "seed":{"dependencies":{"compiler":{"specifier":"3.0.0","version":"3.0.0"}}}
        },
        "packages":{
            "compiler-next@1.0.0":{"resolution":{"integrity":"sha512-next"}},
            "compiler@3.0.0":{"resolution":{"integrity":"sha512-compiler"}},
            "tool@1.0.0":{"resolution":{"integrity":"sha512-tool"},"peerDependencies":{"compiler":"*"}}
        },
        "snapshots":{
            "compiler-next@1.0.0":{},"compiler@3.0.0":{},
            "tool@1.0.0(compiler-next@1.0.0)":{"dependencies":{"compiler":"compiler-next@1.0.0"}}
        }
    }).to_string()).unwrap();
    let manifests = BTreeMap::from([
        (
            ".".into(),
            json!({"dependencies":{"compiler":"npm:compiler-next@1.0.0"}}),
        ),
        (
            "app".into(),
            json!({"dependencies":{"compiler":"3.0.0","tool":"1.0.0"}}),
        ),
        ("seed".into(), json!({"dependencies":{"compiler":"3.0.0"}})),
    ]);
    let config = cfg(&json!({}));
    let output = merge(
        &input,
        &input,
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
    output
        .validate(locksmith::ValidateOptions::default())
        .unwrap();
    let data = output.project().unwrap();
    assert_eq!(
        data["importers"]["."]["dependencies"]["compiler"]["version"],
        "compiler-next@1.0.0"
    );
    assert_eq!(
        data["importers"]["app"]["dependencies"]["tool"]["version"],
        "1.0.0(compiler@3.0.0)"
    );
    assert_eq!(
        data["snapshots"]["tool@1.0.0(compiler@3.0.0)"]["dependencies"]["compiler"],
        "3.0.0"
    );
}

#[test]
fn a_retained_plugin_rebinds_a_peer_supplied_by_a_file_alias() {
    let lock = |version: &str, plugin: &str, registry_peer: bool| {
        let path = format!("vendor/pkg@{version}");
        let directory = format!("file:{path}");
        let provider = format!("@org/real@{directory}");
        let peer = if registry_peer { version } else { &directory };
        let plugin_pin = format!("file:{plugin}(@org/real@{peer})");
        let mut doc = json!({
            "lockfileVersion":"9.0", "settings":{"autoInstallPeers":false,"excludeLinksFromLockfile":false},
            "importers":{".":{"dependencies":{
                "compat":{"specifier":directory,"version":provider},
                "plugin":{"specifier":format!("file:{plugin}"),"version":plugin_pin}
            }}},
            "packages":{
                &provider:{"resolution":{"directory":path,"type":"directory"}},
                format!("plugin@file:{plugin}"):{"resolution":{"directory":plugin,"type":"directory"},"peerDependencies":{"@org/real":"*"}}
            },
            "snapshots":{&provider:{},format!("plugin@{plugin_pin}"):{"dependencies":{"@org/real":peer}}}
        });
        if registry_peer {
            let key = format!("@org/real@{version}");
            doc["packages"][&key] = json!({"resolution":{"integrity":"sha512-registry"}});
            doc["snapshots"][&key] = json!({});
        }
        Lockfile::parse(&doc.to_string()).unwrap()
    };
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{
            "compat":"file:vendor/pkg@2.0.0","plugin":"file:vendor/plugin-next"
        }}),
    )]);
    let config = cfg(&json!({"autoInstallPeers":false}));
    let patches = BTreeMap::new();
    let context = MergeContext {
        target: MergeTarget::Theirs,
        manifests: &manifests,
        configurations: [&config; 3],
        configuration: &config,
        patches: &patches,
        registry: None,
    };
    for registry_peer in [false, true] {
        let base = lock("1.0.0", "vendor/plugin", registry_peer);
        let old = lock("1.0.0", "vendor/plugin-next", registry_peer);
        let new = lock("2.0.0", "vendor/plugin", registry_peer);
        let final_lock = lock("2.0.0", "vendor/plugin-next", registry_peer);
        let mixed = merge(&base, &new, &old, Some(&context));
        if registry_peer {
            // The directory locator does not identify its independently resolved registry sibling.
            assert!(matches!(
                mixed,
                Err(LockfileError::ResolutionRequired { .. })
            ));
        } else {
            assert_eq!(mixed.unwrap().project(), final_lock.project());
        }
        let witnessed = merge(&base, &final_lock, &old, Some(&context)).unwrap();
        assert_eq!(witnessed.project(), final_lock.project());
    }
}
