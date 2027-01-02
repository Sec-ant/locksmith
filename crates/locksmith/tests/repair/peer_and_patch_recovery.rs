use super::{LOCK, run};
use locksmith::{Lockfile, LockfileError, RepairContext, Value, WorkspaceConfig, repair};
use serde_json::json;
use std::collections::BTreeMap;

#[test]
fn repair_keeps_the_pnpm_version_specific_group_of_a_linked_dev_peer() {
    let manifests = BTreeMap::from([
        (
            ".".into(),
            json!({"devDependencies":{"sdk":"^1"},"peerDependencies":{"sdk":"^1"}}),
        ),
        ("sdk".into(), json!({"name":"sdk","version":"1.2.0"})),
    ]);
    let settings = json!({"overrides":{"sdk":"link:sdk"}});
    for (version, group) in [("12.16.1", "dependencies"), ("12.17.0", "devDependencies")] {
        let config =
            WorkspaceConfig::from_pnpm_version(&settings, &version.parse().unwrap()).unwrap();
        let mut doc = json!({"lockfileVersion":"9.0","overrides":{"sdk":"link:sdk"},
            "importers":{".":{},"sdk":{}}});
        doc["importers"]["."][group]["sdk"] = json!({"specifier":"link:sdk","version":"link:sdk"});
        let repaired = repair(
            &doc.to_string(),
            &RepairContext {
                manifests: &manifests,
                configuration: &config,
                patches: &BTreeMap::new(),
                parents: &[],
                registry: None,
                no_orphans: false,
            },
        )
        .unwrap();
        assert_eq!(repaired.project().unwrap(), &doc);
    }
}

#[test]
fn recovers_the_exact_missing_peer_snapshot_and_its_transitive_closure() {
    let before = LOCK.replace(
        "  chosen@1.0.1: {}",
        "  chosen@1.0.1:\n    dependencies:\n      child: 3.0.0(peer@1.0.0)",
    );
    let mut donor = Lockfile::parse(&before).unwrap().project().unwrap().clone();
    donor["snapshots"]["child@3.0.0(peer@1.0.0)"] = json!({"dependencies":{"peer":"1.0.0"}});
    donor["snapshots"]["peer@1.0.0"] = json!({});
    donor["packages"]["child@3.0.0"] =
        json!({"resolution": {"integrity":"sha512-child"},"peerDependencies":{"peer":"^1"}});
    donor["packages"]["peer@1.0.0"] = json!({"resolution": {"integrity":"sha512-peer"}});
    donor["importers"]["."]["dependencies"]["stable"]["version"] = json!("2.0.1");
    let parent = Lockfile::parse(&donor.to_string()).unwrap();
    let repaired = run(&before, "^1.0.0", Some(&parent)).unwrap();
    let graph: Value = Lockfile::parse(&repaired)
        .unwrap()
        .project()
        .unwrap()
        .clone();
    assert_eq!(graph["snapshots"], donor["snapshots"]);
    assert_eq!(graph["packages"], donor["packages"]);
    assert_eq!(
        graph["importers"],
        Lockfile::parse(&before).unwrap().project().unwrap()["importers"]
    );
    assert_eq!(run(&repaired, "^1.0.0", None).unwrap(), repaired);
}

#[test]
fn changing_a_direct_provider_repairs_only_its_consumers_peer_identity() {
    let current = json!({
        "lockfileVersion":"9.0",
        "importers":{".":{"dependencies":{"engine":{"specifier":"1.0.0","version":"1.0.0"},"plugin":{"specifier":"1.0.0","version":"1.0.0(engine@1.0.0)"}}}},
        "packages":{"engine@1.0.0":{"resolution":{}},"engine@2.0.0":{"resolution":{}},"plugin@1.0.0":{"resolution":{},"peerDependencies":{"engine":"*"}}},
        "snapshots":{"engine@1.0.0":{},"engine@2.0.0":{},"plugin@1.0.0(engine@1.0.0)":{"dependencies":{"engine":"1.0.0"}},"plugin@1.0.0(engine@2.0.0)":{"dependencies":{"engine":"2.0.0"}}}
    });
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"dependencies":{"engine":"2.0.0","plugin":"1.0.0"}}),
    )]);
    let ctx = RepairContext {
        manifests: &manifests,
        configuration: &WorkspaceConfig::default(),
        patches: &BTreeMap::new(),
        parents: &[],
        registry: None,
        no_orphans: false,
    };
    let mut missing = current.clone();
    missing["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("plugin@1.0.0(engine@2.0.0)");
    for input in [&current, &missing] {
        let repaired = repair(&input.to_string(), &ctx).unwrap();
        let doc = repaired.project().unwrap();
        assert_eq!(
            doc["importers"]["."]["dependencies"]["plugin"]["version"],
            "1.0.0(engine@2.0.0)"
        );
        assert_eq!(doc["packages"], current["packages"]);
        assert_eq!(doc["snapshots"], current["snapshots"]);
    }
}

#[test]
fn changing_a_direct_provider_rebinds_a_peer_of_a_peer() {
    for dedupe in [true, false] {
        for range in ["*", "^2"] {
            let bridge = if dedupe {
                "1.0.0(widget@1.0.0)".to_owned()
            } else {
                "1.0.0(widget@1.0.0(engine@1.0.0))".to_owned()
            };
            let mut current = json!({
                "lockfileVersion":"9.0",
                "settings":{"autoInstallPeers":true,"dedupePeers":dedupe,"excludeLinksFromLockfile":false},
                "importers":{
                    ".":{},
                    "app":{"dependencies":{
                        "bridge":{"specifier":"1.0.0","version":bridge},
                        "engine":{"specifier":"1.0.0","version":"1.0.0"},
                        "local":{"specifier":"link:local","version":"link:local"}
                    }},
                    "local":{},
                    "witness":{"dependencies":{
                        "engine":{"specifier":"2.0.0","version":"2.0.0"}
                    }}
                },
                "packages":{
                    "bridge@1.0.0":{"resolution":{"integrity":"sha512-bridge"},"peerDependencies":{"widget":"^1"}},
                    "widget@1.0.0":{"resolution":{"integrity":"sha512-widget"},"peerDependencies":{"engine":range}},
                    "engine@1.0.0":{"resolution":{"integrity":"sha512-one"}},
                    "engine@2.0.0":{"resolution":{"integrity":"sha512-two"}}
                },
                "snapshots":{
                    format!("bridge@{bridge}"):{"dependencies":{"widget":"1.0.0(engine@1.0.0)"}},
                    "widget@1.0.0(engine@1.0.0)":{"dependencies":{"engine":"1.0.0"}},
                    "engine@1.0.0":{},
                    "engine@2.0.0":{}
                }
            });
            let manifests = BTreeMap::from([
                (
                    ".".into(),
                    json!({"private":true,"packageManager":"pnpm@12.30.1"}),
                ),
                (
                    "app".into(),
                    json!({"name":"app","dependencies":{"bridge":"1.0.0","engine":"2.0.0","local":"link:local"}}),
                ),
                ("local".into(), json!({"name":"local"})),
                (
                    "witness".into(),
                    json!({"name":"witness","dependencies":{"engine":"2.0.0"}}),
                ),
            ]);
            let config = WorkspaceConfig::from_pnpm_version(
                &json!({"autoInstallPeers":true,"dedupePeers":dedupe,"pmOnFail":"ignore"}),
                &"12.30.1".parse().unwrap(),
            )
            .unwrap();
            let context = RepairContext {
                manifests: &manifests,
                configuration: &config,
                patches: &BTreeMap::new(),
                parents: &[],
                registry: None,
                no_orphans: true,
            };
            let repaired = repair(&current.to_string(), &context).unwrap();
            repaired
                .validate(locksmith::ValidateOptions {
                    no_orphans: true,
                    ..Default::default()
                })
                .unwrap();
            assert!(
                locksmith::inspect_peers(&repaired, &config.peer_rules, Some(&manifests))
                    .is_empty()
            );
            let doc = repaired.project().unwrap();
            let expected_bridge = if dedupe {
                bridge.clone()
            } else {
                "1.0.0(widget@1.0.0(engine@2.0.0))".to_owned()
            };
            assert_eq!(
                doc["importers"]["app"]["dependencies"]["bridge"]["version"],
                expected_bridge
            );
            assert_eq!(
                doc["snapshots"][format!("bridge@{expected_bridge}")]["dependencies"]["widget"],
                "1.0.0(engine@2.0.0)"
            );
            assert_eq!(
                doc["snapshots"]["widget@1.0.0(engine@2.0.0)"]["dependencies"]["engine"],
                "2.0.0"
            );
            assert!(doc["snapshots"].get("widget@1.0.0(engine@1.0.0)").is_none());
            assert!(doc["snapshots"].get("engine@1.0.0").is_none());
            assert_eq!(
                repair(&repaired.to_yaml(Default::default()).unwrap(), &context)
                    .unwrap()
                    .project(),
                Some(doc)
            );
            // Without orphan pruning the superseded instances remain preserved.
            let context = RepairContext {
                no_orphans: false,
                ..context
            };
            let kept = repair(&current.to_string(), &context).unwrap();
            let doc = kept.project().unwrap();
            assert!(doc["snapshots"].get("widget@1.0.0(engine@1.0.0)").is_some());
            assert!(doc["snapshots"].get("engine@1.0.0").is_some());
            current["importers"]["app"]["dependencies"]["engine"]["version"] = json!("2.0.0");
            assert_eq!(
                doc["importers"]["app"]["dependencies"]["engine"]["version"],
                "2.0.0"
            );
        }
    }
}

#[test]
fn a_shared_rebound_peer_is_installed_once_for_multiple_consumers() {
    let current = json!({
        "lockfileVersion":"9.0",
        "settings":{"autoInstallPeers":true,"dedupePeers":true,"excludeLinksFromLockfile":false},
        "importers":{
            ".":{},
            "app":{"dependencies":{
                "bridge-one":{"specifier":"1.0.0","version":"1.0.0(widget@1.0.0)"},
                "bridge-two":{"specifier":"1.0.0","version":"1.0.0(widget@1.0.0)"},
                "engine":{"specifier":"1.0.0","version":"1.0.0"}
            }},
            "witness":{"dependencies":{
                "engine":{"specifier":"2.0.0","version":"2.0.0"}
            }}
        },
        "packages":{
            "bridge-one@1.0.0":{"resolution":{"integrity":"sha512-one"},"peerDependencies":{"widget":"^1"}},
            "bridge-two@1.0.0":{"resolution":{"integrity":"sha512-two"},"peerDependencies":{"widget":"^1"}},
            "widget@1.0.0":{"resolution":{"integrity":"sha512-widget"},"peerDependencies":{"engine":"*"}},
            "engine@1.0.0":{"resolution":{"integrity":"sha512-engine-one"}},
            "engine@2.0.0":{"resolution":{"integrity":"sha512-engine-two"}}
        },
        "snapshots":{
            "bridge-one@1.0.0(widget@1.0.0)":{"dependencies":{"widget":"1.0.0(engine@1.0.0)"}},
            "bridge-two@1.0.0(widget@1.0.0)":{"dependencies":{"widget":"1.0.0(engine@1.0.0)"}},
            "widget@1.0.0(engine@1.0.0)":{"dependencies":{"engine":"1.0.0"}},
            "engine@1.0.0":{},
            "engine@2.0.0":{}
        }
    });
    let manifests = BTreeMap::from([
        (
            ".".into(),
            json!({"private":true,"packageManager":"pnpm@12.30.1"}),
        ),
        (
            "app".into(),
            json!({"name":"app","dependencies":{"bridge-one":"1.0.0","bridge-two":"1.0.0","engine":"2.0.0"}}),
        ),
        (
            "witness".into(),
            json!({"name":"witness","dependencies":{"engine":"2.0.0"}}),
        ),
    ]);
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"autoInstallPeers":true,"dedupePeers":true,"pmOnFail":"ignore"}),
        &"12.30.1".parse().unwrap(),
    )
    .unwrap();
    let repaired = repair(
        &current.to_string(),
        &RepairContext {
            manifests: &manifests,
            configuration: &config,
            patches: &BTreeMap::new(),
            parents: &[],
            registry: None,
            no_orphans: true,
        },
    )
    .unwrap();
    let doc = repaired.project().unwrap();
    for bridge in ["bridge-one", "bridge-two"] {
        assert_eq!(
            doc["snapshots"][format!("{bridge}@1.0.0(widget@1.0.0)")]["dependencies"]["widget"],
            "1.0.0(engine@2.0.0)"
        );
    }
    assert_eq!(
        doc["snapshots"]["widget@1.0.0(engine@2.0.0)"]["dependencies"]["engine"],
        "2.0.0"
    );
}

const LEFT: (&str, &str) = ("left", "1.0.0");
const RIGHT: (&str, &str) = ("right", "2.0.0");
const PLUGIN: &str = "plugin@1.0.0";

// The importer names the plugin with an explicit selector. Its bridge
// selects the same plugin implicitly through the sibling host.
fn v13_branches(apps: &[(&str, &str)]) -> Value {
    let mut doc = json!({
        "lockfileVersion":"13.0","projects":{".":{}},
        "packages":{PLUGIN:{"integrity":"sha512-plugin",
            "peerDependencies":{"host":"*"},"snapshots":[]}}
    });
    for &(id, host) in apps {
        let bridge = format!("bridge-{id}");
        doc["packages"][format!("{bridge}@1.0.0")] = json!({
            "integrity":"sha512-bridge","dependencies":{"host":host,"plugin":"1.0.0"}
        });
        doc["projects"][id] = json!({"dependencies":{
            bridge:"1.0.0","plugin":{"specifier":"1.0.0","with":{"host":host}}
        }});
        doc["packages"][format!("host@{host}")] = json!({"integrity":"sha512-host"});
        doc["packages"][PLUGIN]["snapshots"]
            .as_array_mut()
            .unwrap()
            .push(json!({"peerDependencies":{"host":{"version":host}}}));
    }
    doc
}

fn without_plugin_variant(mut doc: Value, removed: Option<usize>) -> Value {
    let packages = doc["packages"].as_object_mut().unwrap();
    if let Some(index) = removed {
        packages[PLUGIN]["snapshots"]
            .as_array_mut()
            .unwrap()
            .remove(index);
    } else {
        packages.remove(PLUGIN).unwrap();
    }
    doc
}

fn parse_branch(doc: &Value) -> Lockfile {
    Lockfile::parse(&doc.to_string()).unwrap()
}

fn repair_v13_branches(doc: &Value, parents: &[&Lockfile]) -> Result<Lockfile, LockfileError> {
    let mut manifests = BTreeMap::from([(".".into(), json!({}))]);
    for id in ["left", "right"] {
        manifests.insert(
            id.into(),
            json!({"dependencies":{format!("bridge-{id}"):"1.0.0","plugin":"1.0.0"}}),
        );
    }
    repair_v13(doc, &manifests, parents)
}

fn repair_v13(
    doc: &Value,
    manifests: &BTreeMap<String, Value>,
    parents: &[&Lockfile],
) -> Result<Lockfile, LockfileError> {
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"lockfile":{"format":"v13"},"dedupePeers":doc["settings"]["dedupePeers"] == true}),
        &"12.31.0".parse().unwrap(),
    )
    .unwrap();
    repair(
        &doc.to_string(),
        &RepairContext {
            manifests,
            configuration: &config,
            patches: &BTreeMap::new(),
            parents: &parents.iter().map(|&p| (p, &config)).collect::<Vec<_>>(),
            registry: None,
            no_orphans: false,
        },
    )
}

#[test]
fn v13_a_late_consumer_remembers_a_sibling_variant_was_recovered() {
    let manifests = BTreeMap::from([
        (
            ".".into(),
            json!({"dependencies":{"engine":"1.0.0","plugin":"1.0.0","outer":"1.0.0"}}),
        ),
        (
            "other".into(),
            json!({"dependencies":{"engine":"2.0.0","plugin":"1.0.0"}}),
        ),
    ]);
    let full = json!({
        "lockfileVersion":"13.0","settings":{"dedupePeers":true},"projects":manifests,
        "packages":{
            "outer@1.0.0":{"integrity":"sha512-outer","dependencies":{
                "bridge":"1.0.0","engine":"3.0.0","host":"1.0.0","plugin":"1.0.0"}},
            "bridge@1.0.0":{"integrity":"sha512-bridge","dependencies":{
                "host":"1.0.0","plugin":{"version":"1.0.0","with":{"engine":"3.0.0"}}}},
            "engine@1.0.0":{"integrity":"sha512-one"},
            "engine@2.0.0":{"integrity":"sha512-two"},
            "engine@3.0.0":{"integrity":"sha512-three"},
            "host@1.0.0":{"integrity":"sha512-host","peerDependencies":{"engine":{"specifier":"*","optional":true}},
                "snapshots":[{},{"peerDependencies":{"engine":{"version":"3.0.0"}}}]},
            PLUGIN:{"integrity":"sha512-plugin","peerDependencies":{"engine":"*","host":{"specifier":"*","optional":true}},
                "snapshots":[
                    {"peerDependencies":{"engine":{"version":"1.0.0"}}},
                    {"peerDependencies":{"engine":{"version":"2.0.0"}}},
                    {"peerDependencies":{"engine":{"version":"3.0.0"},"host":{"version":"1.0.0"}}}
                ]}
        }
    });
    let parent = parse_branch(&full);
    let mut damaged = without_plugin_variant(full, Some(0));
    damaged["packages"]
        .as_object_mut()
        .unwrap()
        .remove("outer@1.0.0");
    // With outer missing, bridge supplies its bare host to the detached
    // third plugin. dedupePeers keeps the plugin key unchanged.
    let host = |lock: &Lockfile| {
        lock.project().unwrap()["snapshots"]["plugin@1.0.0(engine@3.0.0)(host@1.0.0)"]["optionalDependencies"]["host"].clone()
    };
    assert_eq!(host(&parent), "1.0.0(engine@3.0.0)");
    assert_eq!(host(&parse_branch(&damaged)), "1.0.0");
    let repaired = repair_v13(&damaged, &manifests, &[&parent]).unwrap();
    assert_eq!(host(&repaired), host(&parent));
    assert!(repaired.documents_equal(&parent));
}

#[test]
fn v13_restoring_an_ancestor_recovers_the_newly_reachable_peer_variant() {
    let manifests = BTreeMap::from([
        (".".into(), json!({"dependencies":{"outer":"1.0.0"}})),
        (
            "app".into(),
            json!({"dependencies":{"host":"2.0.0","plugin":"1.0.0"}}),
        ),
    ]);
    let full = json!({
        "lockfileVersion":"13.0","projects":manifests,
        "packages":{
            "outer@1.0.0":{"integrity":"sha512-outer","dependencies":{"inner":"1.0.0"}},
            "inner@1.0.0":{"integrity":"sha512-inner","dependencies":{"host":"1.0.0","plugin":"1.0.0"}},
            "host@1.0.0":{"integrity":"sha512-one"},
            "host@2.0.0":{"integrity":"sha512-two"},
            PLUGIN:{"integrity":"sha512-plugin","peerDependencies":{"host":"*"},"snapshots":[
                {"peerDependencies":{"host":{"version":"1.0.0"}}},
                {"peerDependencies":{"host":{"version":"2.0.0"}}}
            ]}
        }
    });
    let parent = parse_branch(&full);
    for mut doc in [full.clone(), without_plugin_variant(full, Some(0))] {
        // Inner has no other path from a project while outer is missing.
        for remove_outer in [false, true] {
            if remove_outer {
                doc["packages"]
                    .as_object_mut()
                    .unwrap()
                    .remove("outer@1.0.0");
            }
            let lock = repair_v13(&doc, &manifests, &[&parent]).unwrap();
            assert_eq!(
                lock.project().unwrap()["snapshots"]["inner@1.0.0"]["dependencies"]["plugin"],
                "1.0.0(host@1.0.0)"
            );
            assert!(lock.documents_equal(&parent));
        }
    }
}

#[test]
fn v13_recovers_the_unbound_directory_variant_after_path_normalization() {
    for dir in ["lib", "lib(x)", "lib(", "lib)"] {
        let root = json!({"dependencies":{"lib":format!("file:{dir}")}});
        let other = json!({"dependencies":{"lib":format!("file:../{dir}"),"host":"1.0.0"}});
        let manifests = BTreeMap::from([(".".into(), root), ("other".into(), other)]);
        let key = format!("lib@file:{dir}");
        let mut doc = json!({
            "lockfileVersion":"13.0","projects":manifests,
            "packages":{
                key.clone():{"peerDependencies":{"host":{"specifier":"*","optional":true}},
                    "snapshots":[{},{"peerDependencies":{"host":{"version":"1.0.0"}}}]},
                "host@1.0.0":{"integrity":"sha512-host"}
            }
        });
        doc["projects"]["other"]["dependencies"]["lib"] =
            json!({"specifier":format!("file:../{dir}"),"version":format!("file:{dir}")});
        let parent = parse_branch(&doc);
        doc["packages"][key]["snapshots"]
            .as_array_mut()
            .unwrap()
            .remove(0);
        let lock = repair_v13(&doc, &manifests, &[&parent]).unwrap();
        assert!(lock.documents_equal(&parent), "{dir}: {:?}", lock.project());
    }
}

#[test]
fn v13_compact_peer_instances_are_recovered_from_separate_branches() {
    let full = v13_branches(&[LEFT, RIGHT]);
    let expected = parse_branch(&full);
    let a = parse_branch(&v13_branches(&[LEFT]));
    let b = parse_branch(&v13_branches(&[RIGHT]));
    let stale = parse_branch(&v13_branches(&[("left", "2.0.0")]));
    // A surviving reference without its target cannot contradict a witness.
    let partial = parse_branch(&without_plugin_variant(v13_branches(&[LEFT]), None));
    for removed in [None, Some(0), Some(1)] {
        let doc = without_plugin_variant(full.clone(), removed);
        for parents in [
            &[&a, &b][..],
            &[&b, &a],
            &[&stale, &b, &a],
            &[&partial, &a, &b],
        ] {
            let lock = repair_v13_branches(&doc, parents).unwrap();
            lock.validate(Default::default()).unwrap();
            assert!(
                lock.documents_equal(&expected),
                "{removed:?}: {:?}",
                lock.project()
            );
            let text = lock.to_yaml(Default::default()).unwrap();
            assert!(
                Lockfile::parse(&text).unwrap().documents_equal(&expected),
                "{text}"
            );
        }
    }
}

#[test]
fn v13_compact_matches_a_named_host_to_its_relative_reference() {
    let mut full = v13_branches(&[LEFT, RIGHT]);
    let witness = parse_branch(&full);
    full["projects"]["left"]["dependencies"]["plugin"]["with"]["host"] = json!("host@1.0.0");
    full["packages"]["bridge-left@1.0.0"]["dependencies"]["host"] = json!("host@1.0.0");
    let unchanged = repair_v13_branches(&full, &[]).unwrap();
    assert!(unchanged.documents_equal(&parse_branch(&full)));
    let damaged = without_plugin_variant(full, None);
    let lock = repair_v13_branches(&damaged, &[&witness]).unwrap();
    let graph = lock.project().unwrap();
    let instance = "1.0.0(host@1.0.0)";
    assert_eq!(
        graph["importers"]["left"]["dependencies"]["plugin"]["version"],
        instance
    );
    assert_eq!(
        graph["snapshots"]["bridge-left@1.0.0"]["dependencies"]["plugin"],
        instance
    );
}

#[test]
fn v13_compact_ignores_a_selector_removed_from_the_final_manifest() {
    let mut doc = v13_branches(&[LEFT, RIGHT]);
    let expected = parse_branch(&doc);
    doc["projects"]["left"]["dependencies"]["retired"] = json!({
        "specifier":"npm:plugin@1.0.0","version":"plugin@1.0.0","with":{"host":"3.0.0"}
    });
    let lock = repair_v13_branches(&doc, &[]).unwrap();
    assert!(lock.documents_equal(&expected));
}

#[test]
fn a_healthy_ancestor_selection_outweighs_an_alternative_parent_scope() {
    let manifests = BTreeMap::from([
        (
            ".".into(),
            json!({"dependencies":{"consumer":"1.0.0","plugin":"1.0.0"}}),
        ),
        (
            "other".into(),
            json!({"dependencies":{"host":"1.0.0","plugin":"1.0.0"}}),
        ),
    ]);
    let mut doc = json!({
        "lockfileVersion":"13.0", "projects":manifests,
        "packages":{
            "consumer@1.0.0":{"integrity":"sha512-consumer","dependencies":{"host":"1.0.0"},
                "peerDependencies":{"plugin":{"specifier":"*","version":"1.0.0"}}},
            "host@1.0.0":{"integrity":"sha512-host"},
            "plugin@1.0.0":{"integrity":"sha512-plugin",
                "peerDependencies":{"host":{"specifier":"*","optional":true}},
                "snapshots":[{},{"peerDependencies":{"host":{"version":"1.0.0"}}}]}
        }
    });
    let original = doc.to_string();
    let current = parse_branch(&doc);
    doc["projects"]["."]["dependencies"]["plugin"] =
        json!({"specifier":"1.0.0","with":{"host":"1.0.0"}});
    let other = parse_branch(&doc);
    assert_ne!(
        current.project().unwrap()["snapshots"],
        other.project().unwrap()["snapshots"]
    );
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"lockfile":{"format":"v13"}}),
        &"12.31.0".parse().unwrap(),
    )
    .unwrap();
    let lock = repair(
        &original,
        &RepairContext {
            manifests: &manifests,
            configuration: &config,
            patches: &BTreeMap::new(),
            parents: &[(&other, &config)],
            registry: None,
            no_orphans: false,
        },
    )
    .unwrap();
    assert!(lock.documents_equal(&current));
    assert_eq!(lock.to_yaml(Default::default()).unwrap(), original);
}

#[test]
fn compact_selectors_follow_the_retained_pin_across_manifest_edits() {
    let full = v13_branches(&[LEFT, RIGHT]);
    let witness = parse_branch(&full);
    let damaged = without_plugin_variant(full, Some(0)).to_string();
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"lockfile":{"format":"v13"}}),
        &"12.31.0".parse().unwrap(),
    )
    .unwrap();
    for group in ["dependencies", "devDependencies"] {
        let mut manifests = BTreeMap::from([
            (".".to_string(), json!({})),
            (
                "left".into(),
                json!({"dependencies":{"bridge-left":"1.0.0"}}),
            ),
            (
                "right".into(),
                json!({"dependencies":{"bridge-right":"1.0.0","plugin":"1.0.0"}}),
            ),
        ]);
        manifests.get_mut("left").unwrap()[group]["plugin"] = json!("^1");
        let lock = repair(
            &damaged,
            &RepairContext {
                manifests: &manifests,
                configuration: &config,
                patches: &BTreeMap::new(),
                parents: &[(&witness, &config)],
                registry: None,
                no_orphans: false,
            },
        )
        .unwrap();
        assert_eq!(
            lock.project().unwrap()["importers"]["left"][group]["plugin"],
            json!({"specifier":"^1","version":"1.0.0(host@1.0.0)"})
        );
    }
}

#[test]
fn v13_compact_peer_conflicts_require_two_witnesses_for_the_same_live_edge() {
    let mut full = v13_branches(&[LEFT, RIGHT]);
    let mut alternative = v13_branches(&[("left", "2.0.0")]);
    // With no selector or sibling host the left project's two possible
    // bindings are indistinguishable. The bridge still has its sibling.
    let mut damaged = without_plugin_variant(full.clone(), None);
    damaged["projects"]["left"]["dependencies"]["plugin"] = json!("1.0.0");
    let a = parse_branch(&full);
    let b = parse_branch(&alternative);
    for sources in [[&a, &b], [&b, &a]] {
        let error = repair_v13_branches(&damaged, &sources).unwrap_err();
        assert!(
            matches!(error, LockfileError::ResolutionRequired { path, request: None, .. }
            if path == ["importers", "left", "dependencies", "plugin"])
        );
    }

    // Without a sibling to distinguish the two plugin instances, a bridge
    // from a different artifact must not contradict the installed bridge.
    let mut missing = without_plugin_variant(full.clone(), None);
    let bridge = "bridge-left@1.0.0";
    missing["packages"][bridge]["dependencies"]
        .as_object_mut()
        .unwrap()
        .remove("host");
    let mut foreign = alternative.clone();
    foreign["packages"][bridge]["integrity"] = json!("sha512-foreign");
    let lock = repair_v13_branches(&missing, &[&parse_branch(&foreign), &a]).unwrap();
    assert_eq!(
        lock.project().unwrap()["snapshots"][bridge]["dependencies"]["plugin"],
        "1.0.0(host@1.0.0)"
    );

    // Moving the ambiguous edge to an unreachable owner removes its vote.
    damaged["projects"]["left"] = full["projects"]["left"].clone();
    for doc in [&mut full, &mut alternative, &mut damaged] {
        doc["packages"]["orphan@1.0.0"] =
            json!({"integrity":"sha512-orphan","dependencies":{"plugin":"1.0.0"}});
    }
    for (doc, host) in [(&mut full, "1.0.0"), (&mut alternative, "2.0.0")] {
        doc["packages"]["orphan@1.0.0"]["dependencies"]["plugin"] =
            json!({"version":"1.0.0", "with":{"host":host}});
    }
    let parents = [&parse_branch(&full), &parse_branch(&alternative)];
    for remove_bridge in [false, true] {
        if remove_bridge {
            damaged["packages"]
                .as_object_mut()
                .unwrap()
                .remove("bridge-right@1.0.0");
        }
        let restored = repair_v13_branches(&damaged, &parents).unwrap();
        assert_eq!(
            restored.project().unwrap()["snapshots"]["orphan@1.0.0"]["dependencies"]["plugin"],
            "1.0.0"
        );
    }

    // The very same disagreement matters if the restored bridge reaches the orphan.
    full["packages"]["bridge-right@1.0.0"]["dependencies"]["orphan"] = json!("1.0.0");
    let error = repair_v13_branches(&damaged, &[&parse_branch(&full), parents[1]]).unwrap_err();
    assert!(
        matches!(error, LockfileError::ResolutionRequired { path, .. }
        if path == ["snapshots", "orphan@1.0.0", "dependencies", "plugin"])
    );
}

#[test]
fn v13_compact_does_not_accept_the_last_variant_without_matching_evidence() {
    let damaged = without_plugin_variant(v13_branches(&[LEFT, RIGHT]), Some(0));
    let mut artifact = v13_branches(&[LEFT]);
    artifact["packages"][PLUGIN]["integrity"] = json!("sha512-other");
    let mut release = v13_branches(&[LEFT]);
    let packages = release["packages"].as_object_mut().unwrap();
    let plugin = packages.remove(PLUGIN).unwrap();
    packages.insert("plugin@2.0.0".into(), plugin);
    release["projects"]["left"]["dependencies"]["plugin"] = json!("2.0.0");
    release["packages"]["bridge-left@1.0.0"]["dependencies"]["plugin"] = json!("2.0.0");
    let mut unbound = v13_branches(&[LEFT]);
    unbound["packages"][PLUGIN] = json!({"integrity":"sha512-plugin"});
    unbound["projects"]["left"]["dependencies"]["plugin"] = json!("1.0.0");
    for other in [artifact, release, unbound, v13_branches(&[RIGHT])] {
        let result = repair_v13_branches(&damaged, &[&parse_branch(&other)]);
        assert!(
            matches!(result, Err(LockfileError::ResolutionRequired { path, .. })
                if path == ["importers", "left", "dependencies", "plugin"]),
            "{other}"
        );
    }
}

#[test]
fn v13_repair_rebinds_a_peer_of_a_peer() {
    let current = json!({
        "lockfileVersion":"13.0",
        "settings":{
            "autoDedupe":false,"autoInstallPeers":true,"dedupeInjectedDeps":true,
            "dedupePeerDependents":true,"dedupePeers":true,"excludeLinksFromLockfile":false,
            "linkWorkspacePackages":false
        },
        "projects":{
            ".":{"dependencies":{"bridge":"1.0.0","engine":"1.0.0"}},
            "witness":{"dependencies":{"engine":"2.0.0"}}
        },
        "packages":{
            "bridge@1.0.0":{
                "integrity":"sha512-bridge",
                "peerDependencies":{"widget":{"specifier":"^1","version":"1.0.0"}}
            },
            "widget@1.0.0":{
                "integrity":"sha512-widget",
                "peerDependencies":{"engine":{"specifier":"*","version":"1.0.0"}}
            },
            "engine@1.0.0":{"integrity":"sha512-one"},
            "engine@2.0.0":{"integrity":"sha512-two"}
        }
    });
    let manifests = BTreeMap::from([
        (
            ".".into(),
            json!({"dependencies":{"bridge":"1.0.0","engine":"2.0.0"}}),
        ),
        ("witness".into(), json!({"dependencies":{"engine":"2.0.0"}})),
    ]);
    let parent = Lockfile::parse(
        &json!({
            "lockfileVersion":"13.0",
            "settings":{
                "autoDedupe":false,"autoInstallPeers":true,"dedupeInjectedDeps":true,
                "dedupePeerDependents":true,"dedupePeers":true,"excludeLinksFromLockfile":false,
                "linkWorkspacePackages":false
            },
            "projects":{
                ".":{"dependencies":{"bridge":"1.0.0","engine":"2.0.0"}},
                "witness":{"dependencies":{"engine":"2.0.0"}}
            },
            "packages":{
                "bridge@1.0.0":{
                    "integrity":"sha512-bridge",
                    "peerDependencies":{"widget":{"specifier":"^1","version":"1.0.0"}}
                },
                "widget@1.0.0":{
                    "integrity":"sha512-widget",
                    "peerDependencies":{"engine":{"specifier":"*","version":"2.0.0"}}
                },
                "engine@2.0.0":{"integrity":"sha512-two"}
            }
        })
        .to_string(),
    )
    .unwrap();
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"lockfile":{"format":"v13"},"autoInstallPeers":true,"dedupePeers":true}),
        &"12.29.0".parse().unwrap(),
    )
    .unwrap();
    let repaired = repair(
        &current.to_string(),
        &RepairContext {
            manifests: &manifests,
            configuration: &config,
            patches: &BTreeMap::new(),
            parents: &[(&parent, &config)],
            registry: None,
            no_orphans: true,
        },
    )
    .unwrap();
    repaired
        .validate(locksmith::ValidateOptions {
            no_orphans: true,
            ..Default::default()
        })
        .unwrap();
    let doc = repaired.project().unwrap();
    assert_eq!(
        doc["importers"]["."]["dependencies"]["bridge"]["version"],
        "1.0.0(widget@1.0.0)"
    );
    assert_eq!(
        doc["snapshots"]["bridge@1.0.0(widget@1.0.0)"]["dependencies"]["widget"],
        "1.0.0(engine@2.0.0)"
    );
    assert_eq!(
        doc["snapshots"]["widget@1.0.0(engine@2.0.0)"]["dependencies"]["engine"],
        "2.0.0"
    );
}

#[test]
fn changing_a_direct_provider_rebinds_a_deeper_peer_chain() {
    let current = json!({
        "lockfileVersion":"9.0",
        "settings":{"autoInstallPeers":true,"dedupePeers":true,"excludeLinksFromLockfile":false},
        "importers":{
            ".":{},
            "app":{"dependencies":{
                "bridge":{"specifier":"1.0.0","version":"1.0.0(mid@1.0.0)"},
                "engine":{"specifier":"1.0.0","version":"1.0.0"}
            }},
            "witness":{"dependencies":{
                "engine":{"specifier":"2.0.0","version":"2.0.0"}
            }}
        },
        "packages":{
            "bridge@1.0.0":{"resolution":{"integrity":"sha512-bridge"},"peerDependencies":{"mid":"^1"}},
            "mid@1.0.0":{"resolution":{"integrity":"sha512-mid"},"peerDependencies":{"widget":"^1"}},
            "widget@1.0.0":{"resolution":{"integrity":"sha512-widget"},"peerDependencies":{"engine":"*"}},
            "engine@1.0.0":{"resolution":{"integrity":"sha512-one"}},
            "engine@2.0.0":{"resolution":{"integrity":"sha512-two"}}
        },
        "snapshots":{
            "bridge@1.0.0(mid@1.0.0)":{"dependencies":{"mid":"1.0.0(widget@1.0.0)"}},
            "mid@1.0.0(widget@1.0.0)":{"dependencies":{"widget":"1.0.0(engine@1.0.0)"}},
            "widget@1.0.0(engine@1.0.0)":{"dependencies":{"engine":"1.0.0"}},
            "engine@1.0.0":{},
            "engine@2.0.0":{}
        }
    });
    let manifests = BTreeMap::from([
        (
            ".".into(),
            json!({"private":true,"packageManager":"pnpm@12.30.1"}),
        ),
        (
            "app".into(),
            json!({"name":"app","dependencies":{"bridge":"1.0.0","engine":"2.0.0"}}),
        ),
        (
            "witness".into(),
            json!({"name":"witness","dependencies":{"engine":"2.0.0"}}),
        ),
    ]);
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"autoInstallPeers":true,"dedupePeers":true,"pmOnFail":"ignore"}),
        &"12.30.1".parse().unwrap(),
    )
    .unwrap();
    let repaired = repair(
        &current.to_string(),
        &RepairContext {
            manifests: &manifests,
            configuration: &config,
            patches: &BTreeMap::new(),
            parents: &[],
            registry: None,
            no_orphans: true,
        },
    )
    .unwrap();
    let doc = repaired.project().unwrap();
    assert_eq!(
        doc["snapshots"]["bridge@1.0.0(mid@1.0.0)"]["dependencies"]["mid"],
        "1.0.0(widget@1.0.0)"
    );
    assert_eq!(
        doc["snapshots"]["mid@1.0.0(widget@1.0.0)"]["dependencies"]["widget"],
        "1.0.0(engine@2.0.0)"
    );
    assert_eq!(
        doc["snapshots"]["widget@1.0.0(engine@2.0.0)"]["dependencies"]["engine"],
        "2.0.0"
    );
}

#[test]
fn a_consumer_with_a_different_concrete_provider_instance_is_preserved() {
    let current = json!({
        "lockfileVersion":"9.0",
        "settings":{"autoInstallPeers":true,"dedupePeers":false,"excludeLinksFromLockfile":false},
        "importers":{
            ".":{},
            "app":{"dependencies":{
                "bridge":{"specifier":"1.0.0","version":"1.0.0(widget@1.0.0(engine@1.0.0(host@2.0.0)))"},
                "engine":{"specifier":"1.0.0","version":"1.0.0(host@1.0.0)"}
            }},
            "witness":{"dependencies":{
                "engine":{"specifier":"2.0.0","version":"2.0.0(host@1.0.0)"}
            }}
        },
        "packages":{
            "bridge@1.0.0":{"resolution":{"integrity":"sha512-bridge"},"peerDependencies":{"widget":"^1"}},
            "widget@1.0.0":{"resolution":{"integrity":"sha512-widget"},"peerDependencies":{"engine":"*"}},
            "engine@1.0.0":{"resolution":{"integrity":"sha512-one"},"peerDependencies":{"host":"*"}},
            "engine@2.0.0":{"resolution":{"integrity":"sha512-two"},"peerDependencies":{"host":"*"}},
            "host@1.0.0":{"resolution":{"integrity":"sha512-host-one"}},
            "host@2.0.0":{"resolution":{"integrity":"sha512-host-two"}}
        },
        "snapshots":{
            "bridge@1.0.0(widget@1.0.0(engine@1.0.0(host@2.0.0)))":{
                "dependencies":{"widget":"1.0.0(engine@1.0.0(host@2.0.0))"}
            },
            "widget@1.0.0(engine@1.0.0(host@2.0.0))":{
                "dependencies":{"engine":"1.0.0(host@2.0.0)"}
            },
            "engine@1.0.0(host@1.0.0)":{"dependencies":{"host":"1.0.0"}},
            "engine@1.0.0(host@2.0.0)":{"dependencies":{"host":"2.0.0"}},
            "engine@2.0.0(host@1.0.0)":{"dependencies":{"host":"1.0.0"}},
            "host@1.0.0":{},
            "host@2.0.0":{}
        }
    });
    let manifests = BTreeMap::from([
        (
            ".".into(),
            json!({"private":true,"packageManager":"pnpm@12.30.1"}),
        ),
        (
            "app".into(),
            json!({"name":"app","dependencies":{"bridge":"1.0.0","engine":"2.0.0"}}),
        ),
        (
            "witness".into(),
            json!({"name":"witness","dependencies":{"engine":"2.0.0"}}),
        ),
    ]);
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"autoInstallPeers":true,"dedupePeers":false,"pmOnFail":"ignore"}),
        &"12.30.1".parse().unwrap(),
    )
    .unwrap();
    let repaired = repair(
        &current.to_string(),
        &RepairContext {
            manifests: &manifests,
            configuration: &config,
            patches: &BTreeMap::new(),
            parents: &[],
            registry: None,
            no_orphans: true,
        },
    )
    .unwrap();
    let doc = repaired.project().unwrap();
    assert_eq!(
        doc["importers"]["app"]["dependencies"]["engine"]["version"],
        "2.0.0(host@1.0.0)"
    );
    let bridge = "1.0.0(widget@1.0.0(engine@1.0.0(host@2.0.0)))";
    assert_eq!(
        doc["importers"]["app"]["dependencies"]["bridge"]["version"],
        bridge
    );
    assert_eq!(
        doc["snapshots"][format!("bridge@{bridge}")]["dependencies"]["widget"],
        "1.0.0(engine@1.0.0(host@2.0.0))"
    );
    assert_eq!(
        doc["snapshots"]["widget@1.0.0(engine@1.0.0(host@2.0.0))"]["dependencies"]["engine"],
        "1.0.0(host@2.0.0)"
    );
}

#[test]
fn a_shared_flattened_root_keeps_each_importers_previous_provider() {
    let current = json!({
        "lockfileVersion":"9.0",
        "settings":{"autoInstallPeers":true,"dedupePeers":true,"excludeLinksFromLockfile":false},
        "importers":{
            ".":{},
            "app-a":{"dependencies":{
                "bridge":{"specifier":"1.0.0","version":"1.0.0(widget@1.0.0)"},
                "engine":{"specifier":"1.0.0","version":"1.0.0"}
            }},
            "app-b":{"dependencies":{
                "bridge":{"specifier":"1.0.0","version":"1.0.0(widget@1.0.0)"},
                "engine":{"specifier":"2.0.0","version":"2.0.0"}
            }},
            "witness":{"dependencies":{
                "engine":{"specifier":"3.0.0","version":"3.0.0"}
            }}
        },
        "packages":{
            "bridge@1.0.0":{"resolution":{"integrity":"sha512-bridge"},"peerDependencies":{"widget":"^1"}},
            "widget@1.0.0":{"resolution":{"integrity":"sha512-widget"},"peerDependencies":{"engine":"*"}},
            "engine@1.0.0":{"resolution":{"integrity":"sha512-one"}},
            "engine@2.0.0":{"resolution":{"integrity":"sha512-two"}},
            "engine@3.0.0":{"resolution":{"integrity":"sha512-three"}}
        },
        "snapshots":{
            "bridge@1.0.0(widget@1.0.0)":{"dependencies":{"widget":"1.0.0(engine@1.0.0)"}},
            "widget@1.0.0(engine@1.0.0)":{"dependencies":{"engine":"1.0.0"}},
            "engine@1.0.0":{},
            "engine@2.0.0":{},
            "engine@3.0.0":{}
        }
    });
    let manifests = BTreeMap::from([
        (
            ".".into(),
            json!({"private":true,"packageManager":"pnpm@12.30.1"}),
        ),
        (
            "app-a".into(),
            json!({"name":"app-a","dependencies":{"bridge":"1.0.0","engine":"3.0.0"}}),
        ),
        (
            "app-b".into(),
            json!({"name":"app-b","dependencies":{"bridge":"1.0.0","engine":"3.0.0"}}),
        ),
        (
            "witness".into(),
            json!({"name":"witness","dependencies":{"engine":"3.0.0"}}),
        ),
    ]);
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"autoInstallPeers":true,"dedupePeers":true,"pmOnFail":"ignore"}),
        &"12.30.1".parse().unwrap(),
    )
    .unwrap();
    let repaired = repair(
        &current.to_string(),
        &RepairContext {
            manifests: &manifests,
            configuration: &config,
            patches: &BTreeMap::new(),
            parents: &[],
            registry: None,
            no_orphans: true,
        },
    )
    .unwrap();
    let doc = repaired.project().unwrap();
    assert_eq!(
        doc["snapshots"]["bridge@1.0.0(widget@1.0.0)"]["dependencies"]["widget"],
        "1.0.0(engine@3.0.0)"
    );
    assert_eq!(
        doc["snapshots"]["widget@1.0.0(engine@3.0.0)"]["dependencies"]["engine"],
        "3.0.0"
    );
    for id in ["app-a", "app-b"] {
        assert_eq!(
            doc["importers"][id]["dependencies"]["engine"]["version"],
            "3.0.0"
        );
    }
}

#[test]
fn distinct_roots_merge_previous_providers_at_a_shared_intermediate() {
    let current = json!({
        "lockfileVersion":"9.0",
        "settings":{"autoInstallPeers":true,"dedupePeers":true,"excludeLinksFromLockfile":false},
        "importers":{
            ".":{},
            "app-a":{"dependencies":{
                "root-a":{"specifier":"1.0.0","version":"1.0.0(mid@1.0.0)"},
                "engine":{"specifier":"1.0.0","version":"1.0.0"}
            }},
            "app-b":{"dependencies":{
                "root-b":{"specifier":"1.0.0","version":"1.0.0(mid@1.0.0)"},
                "engine":{"specifier":"2.0.0","version":"2.0.0"}
            }},
            "witness":{"dependencies":{
                "engine":{"specifier":"3.0.0","version":"3.0.0"}
            }}
        },
        "packages":{
            "root-a@1.0.0":{"resolution":{"integrity":"sha512-a"},"peerDependencies":{"mid":"^1"}},
            "root-b@1.0.0":{"resolution":{"integrity":"sha512-b"},"peerDependencies":{"mid":"^1"}},
            "mid@1.0.0":{"resolution":{"integrity":"sha512-mid"},"peerDependencies":{"widget":"^1"}},
            "widget@1.0.0":{"resolution":{"integrity":"sha512-widget"},"peerDependencies":{"engine":"*"}},
            "engine@1.0.0":{"resolution":{"integrity":"sha512-one"}},
            "engine@2.0.0":{"resolution":{"integrity":"sha512-two"}},
            "engine@3.0.0":{"resolution":{"integrity":"sha512-three"}}
        },
        "snapshots":{
            "root-a@1.0.0(mid@1.0.0)":{"dependencies":{"mid":"1.0.0(widget@1.0.0)"}},
            "root-b@1.0.0(mid@1.0.0)":{"dependencies":{"mid":"1.0.0(widget@1.0.0)"}},
            "mid@1.0.0(widget@1.0.0)":{"dependencies":{"widget":"1.0.0(engine@2.0.0)"}},
            "widget@1.0.0(engine@2.0.0)":{"dependencies":{"engine":"2.0.0"}},
            "engine@1.0.0":{},
            "engine@2.0.0":{},
            "engine@3.0.0":{}
        }
    });
    let manifests = BTreeMap::from([
        (
            ".".into(),
            json!({"private":true,"packageManager":"pnpm@12.30.1"}),
        ),
        (
            "app-a".into(),
            json!({"name":"app-a","dependencies":{"root-a":"1.0.0","engine":"3.0.0"}}),
        ),
        (
            "app-b".into(),
            json!({"name":"app-b","dependencies":{"root-b":"1.0.0","engine":"3.0.0"}}),
        ),
        (
            "witness".into(),
            json!({"name":"witness","dependencies":{"engine":"3.0.0"}}),
        ),
    ]);
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"autoInstallPeers":true,"dedupePeers":true,"pmOnFail":"ignore"}),
        &"12.30.1".parse().unwrap(),
    )
    .unwrap();
    let repaired = repair(
        &current.to_string(),
        &RepairContext {
            manifests: &manifests,
            configuration: &config,
            patches: &BTreeMap::new(),
            parents: &[],
            registry: None,
            no_orphans: true,
        },
    )
    .unwrap();
    let doc = repaired.project().unwrap();
    assert_eq!(
        doc["snapshots"]["mid@1.0.0(widget@1.0.0)"]["dependencies"]["widget"],
        "1.0.0(engine@3.0.0)"
    );
    assert_eq!(
        doc["snapshots"]["widget@1.0.0(engine@3.0.0)"]["dependencies"]["engine"],
        "3.0.0"
    );
}

#[test]
fn removing_a_provider_with_more_than_two_parents_still_repairs() {
    let current = json!({
        "lockfileVersion":"9.0",
        "settings":{"autoInstallPeers":true,"dedupePeers":true,"excludeLinksFromLockfile":false},
        "importers":{
            ".":{"dependencies":{
                "bridge":{"specifier":"1.0.0","version":"1.0.0(widget@1.0.0)"},
                "engine":{"specifier":"1.0.0","version":"1.0.0"}
            }}
        },
        "packages":{
            "bridge@1.0.0":{"resolution":{"integrity":"sha512-bridge"},"peerDependencies":{"widget":"^1"}},
            "widget@1.0.0":{"resolution":{"integrity":"sha512-widget"},"peerDependencies":{"engine":"*"}},
            "engine@1.0.0":{"resolution":{"integrity":"sha512-one"}}
        },
        "snapshots":{
            "bridge@1.0.0(widget@1.0.0)":{"dependencies":{"widget":"1.0.0(engine@1.0.0)"}},
            "widget@1.0.0(engine@1.0.0)":{"dependencies":{"engine":"1.0.0"}},
            "engine@1.0.0":{}
        }
    });
    let parent = Lockfile::parse(&current.to_string()).unwrap();
    let manifests = BTreeMap::from([(
        ".".into(),
        json!({"private":true,"packageManager":"pnpm@12.30.1","dependencies":{"bridge":"1.0.0"}}),
    )]);
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"autoInstallPeers":true,"dedupePeers":true,"pmOnFail":"ignore"}),
        &"12.30.1".parse().unwrap(),
    )
    .unwrap();
    let parents = vec![(&parent, &config), (&parent, &config), (&parent, &config)];
    let repaired = repair(
        &current.to_string(),
        &RepairContext {
            manifests: &manifests,
            configuration: &config,
            patches: &BTreeMap::new(),
            parents: &parents,
            registry: None,
            no_orphans: true,
        },
    )
    .unwrap();
    let doc = repaired.project().unwrap();
    assert!(
        doc["importers"]["."]["dependencies"]
            .get("engine")
            .is_none()
    );
    assert_eq!(
        doc["snapshots"]["bridge@1.0.0(widget@1.0.0)"]["dependencies"]["widget"],
        "1.0.0(engine@1.0.0)"
    );
}

#[test]
fn a_stale_orphan_peer_instance_is_replaced_by_the_witnessed_body() {
    let current = json!({
        "lockfileVersion":"9.0",
        "settings":{"autoInstallPeers":true,"dedupePeers":true,"excludeLinksFromLockfile":false},
        "importers":{
            ".":{},
            "app":{"dependencies":{
                "bridge":{"specifier":"1.0.0","version":"1.0.0(widget@1.0.0)"},
                "engine":{"specifier":"1.0.0","version":"1.0.0"}
            }},
            "witness":{"dependencies":{
                "engine":{"specifier":"2.0.0","version":"2.0.0"}
            }}
        },
        "packages":{
            "bridge@1.0.0":{"resolution":{"integrity":"sha512-bridge"},"peerDependencies":{"widget":"^1"}},
            "widget@1.0.0":{"resolution":{"integrity":"sha512-widget"},"peerDependencies":{"engine":"*"}},
            "engine@1.0.0":{"resolution":{"integrity":"sha512-one"}},
            "engine@2.0.0":{"resolution":{"integrity":"sha512-two"}}
        },
        "snapshots":{
            "bridge@1.0.0(widget@1.0.0)":{"dependencies":{"widget":"1.0.0(engine@1.0.0)"}},
            "widget@1.0.0(engine@1.0.0)":{"dependencies":{"engine":"1.0.0"}},
            "widget@1.0.0(engine@2.0.0)":{"dependencies":{"lost":"1.0.0"}},
            "engine@1.0.0":{},
            "engine@2.0.0":{}
        }
    });
    let manifests = BTreeMap::from([
        (
            ".".into(),
            json!({"private":true,"packageManager":"pnpm@12.30.1"}),
        ),
        (
            "app".into(),
            json!({"name":"app","dependencies":{"bridge":"1.0.0","engine":"2.0.0"}}),
        ),
        (
            "witness".into(),
            json!({"name":"witness","dependencies":{"engine":"2.0.0"}}),
        ),
    ]);
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"autoInstallPeers":true,"dedupePeers":true,"pmOnFail":"ignore"}),
        &"12.30.1".parse().unwrap(),
    )
    .unwrap();
    let repaired = repair(
        &current.to_string(),
        &RepairContext {
            manifests: &manifests,
            configuration: &config,
            patches: &BTreeMap::new(),
            parents: &[],
            registry: None,
            no_orphans: true,
        },
    )
    .unwrap();
    let doc = repaired.project().unwrap();
    assert_eq!(
        doc["snapshots"]["widget@1.0.0(engine@2.0.0)"]["dependencies"],
        json!({"engine":"2.0.0"})
    );
    assert_eq!(
        doc["snapshots"]["bridge@1.0.0(widget@1.0.0)"]["dependencies"]["widget"],
        "1.0.0(engine@2.0.0)"
    );
}

#[test]
fn adding_a_direct_provider_rebinds_an_existing_peer_consumer() {
    let current = json!({
        "lockfileVersion":"9.0",
        "settings":{"autoInstallPeers":true,"dedupePeers":true,"excludeLinksFromLockfile":false},
        "importers":{
            ".":{},
            "app":{"dependencies":{
                "plugin":{"specifier":"1.0.0","version":"1.0.0(engine@1.0.0)"}
            }},
            "witness":{"dependencies":{
                "engine":{"specifier":"2.0.0","version":"2.0.0"}
            }}
        },
        "packages":{
            "plugin@1.0.0":{"resolution":{"integrity":"sha512-plugin"},"peerDependencies":{"engine":"*"}},
            "engine@1.0.0":{"resolution":{"integrity":"sha512-one"}},
            "engine@2.0.0":{"resolution":{"integrity":"sha512-two"}}
        },
        "snapshots":{
            "plugin@1.0.0(engine@1.0.0)":{"dependencies":{"engine":"1.0.0"}},
            "engine@1.0.0":{},
            "engine@2.0.0":{}
        }
    });
    let manifests = BTreeMap::from([
        (
            ".".into(),
            json!({"private":true,"packageManager":"pnpm@12.30.1"}),
        ),
        (
            "app".into(),
            json!({"name":"app","dependencies":{"plugin":"1.0.0","engine":"2.0.0"}}),
        ),
        (
            "witness".into(),
            json!({"name":"witness","dependencies":{"engine":"2.0.0"}}),
        ),
    ]);
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"autoInstallPeers":true,"dedupePeers":true,"pmOnFail":"ignore"}),
        &"12.30.1".parse().unwrap(),
    )
    .unwrap();
    let repaired = repair(
        &current.to_string(),
        &RepairContext {
            manifests: &manifests,
            configuration: &config,
            patches: &BTreeMap::new(),
            parents: &[],
            registry: None,
            no_orphans: true,
        },
    )
    .unwrap();
    let doc = repaired.project().unwrap();
    assert_eq!(
        doc["importers"]["app"]["dependencies"]["engine"]["version"],
        "2.0.0"
    );
    assert_eq!(
        doc["importers"]["app"]["dependencies"]["plugin"]["version"],
        "1.0.0(engine@2.0.0)"
    );
    assert_eq!(
        doc["snapshots"]["plugin@1.0.0(engine@2.0.0)"]["dependencies"]["engine"],
        "2.0.0"
    );
}

#[test]
fn adding_a_provider_rebinds_a_peer_of_a_peer() {
    let current = json!({
        "lockfileVersion":"9.0",
        "settings":{"autoInstallPeers":true,"dedupePeers":true,"excludeLinksFromLockfile":false},
        "importers":{
            ".":{},
            "app":{"dependencies":{
                "bridge":{"specifier":"1.0.0","version":"1.0.0(widget@1.0.0)"}
            }},
            "witness":{"dependencies":{
                "engine":{"specifier":"2.0.0","version":"2.0.0"}
            }}
        },
        "packages":{
            "bridge@1.0.0":{"resolution":{"integrity":"sha512-bridge"},"peerDependencies":{"widget":"^1"}},
            "widget@1.0.0":{"resolution":{"integrity":"sha512-widget"},"peerDependencies":{"engine":"*"}},
            "engine@1.0.0":{"resolution":{"integrity":"sha512-one"}},
            "engine@2.0.0":{"resolution":{"integrity":"sha512-two"}}
        },
        "snapshots":{
            "bridge@1.0.0(widget@1.0.0)":{"dependencies":{"widget":"1.0.0(engine@1.0.0)"}},
            "widget@1.0.0(engine@1.0.0)":{"dependencies":{"engine":"1.0.0"}},
            "engine@1.0.0":{},
            "engine@2.0.0":{}
        }
    });
    let manifests = BTreeMap::from([
        (
            ".".into(),
            json!({"private":true,"packageManager":"pnpm@12.30.1"}),
        ),
        (
            "app".into(),
            json!({"name":"app","dependencies":{"bridge":"1.0.0","engine":"2.0.0"}}),
        ),
        (
            "witness".into(),
            json!({"name":"witness","dependencies":{"engine":"2.0.0"}}),
        ),
    ]);
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"autoInstallPeers":true,"dedupePeers":true,"pmOnFail":"ignore"}),
        &"12.30.1".parse().unwrap(),
    )
    .unwrap();
    let repaired = repair(
        &current.to_string(),
        &RepairContext {
            manifests: &manifests,
            configuration: &config,
            patches: &BTreeMap::new(),
            parents: &[],
            registry: None,
            no_orphans: true,
        },
    )
    .unwrap();
    let doc = repaired.project().unwrap();
    assert_eq!(
        doc["importers"]["app"]["dependencies"]["engine"]["version"],
        "2.0.0"
    );
    assert_eq!(
        doc["snapshots"]["bridge@1.0.0(widget@1.0.0)"]["dependencies"]["widget"],
        "1.0.0(engine@2.0.0)"
    );
    assert_eq!(
        doc["snapshots"]["widget@1.0.0(engine@2.0.0)"]["dependencies"]["engine"],
        "2.0.0"
    );
}

#[test]
fn a_nearer_provider_shadows_a_changed_outer_provider() {
    let current = json!({
        "lockfileVersion":"9.0",
        "settings":{"autoInstallPeers":true,"dedupePeers":true,"excludeLinksFromLockfile":false},
        "importers":{
            ".":{},
            "app":{"dependencies":{
                "bridge":{"specifier":"1.0.0","version":"1.0.0(widget@1.0.0)"},
                "engine":{"specifier":"1.0.0","version":"1.0.0"}
            }},
            "witness":{"dependencies":{
                "engine":{"specifier":"2.0.0","version":"2.0.0"}
            }}
        },
        "packages":{
            "bridge@1.0.0":{"resolution":{"integrity":"sha512-bridge"},"peerDependencies":{"widget":"^1"}},
            "widget@1.0.0":{"resolution":{"integrity":"sha512-widget"},"peerDependencies":{"engine":"*"}},
            "engine@1.0.0":{"resolution":{"integrity":"sha512-one"}},
            "engine@2.0.0":{"resolution":{"integrity":"sha512-two"}}
        },
        "snapshots":{
            "bridge@1.0.0(widget@1.0.0)":{"dependencies":{"engine":"1.0.0","widget":"1.0.0(engine@1.0.0)"}},
            "widget@1.0.0(engine@1.0.0)":{"dependencies":{"engine":"1.0.0"}},
            "engine@1.0.0":{},
            "engine@2.0.0":{}
        }
    });
    let manifests = BTreeMap::from([
        (
            ".".into(),
            json!({"private":true,"packageManager":"pnpm@12.30.1"}),
        ),
        (
            "app".into(),
            json!({"name":"app","dependencies":{"bridge":"1.0.0","engine":"2.0.0"}}),
        ),
        (
            "witness".into(),
            json!({"name":"witness","dependencies":{"engine":"2.0.0"}}),
        ),
    ]);
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"autoInstallPeers":true,"dedupePeers":true,"pmOnFail":"ignore"}),
        &"12.30.1".parse().unwrap(),
    )
    .unwrap();
    let repaired = repair(
        &current.to_string(),
        &RepairContext {
            manifests: &manifests,
            configuration: &config,
            patches: &BTreeMap::new(),
            parents: &[],
            registry: None,
            no_orphans: true,
        },
    )
    .unwrap();
    let doc = repaired.project().unwrap();
    assert_eq!(
        doc["importers"]["app"]["dependencies"]["engine"]["version"],
        "2.0.0"
    );
    assert_eq!(
        doc["snapshots"]["bridge@1.0.0(widget@1.0.0)"]["dependencies"]["widget"],
        "1.0.0(engine@1.0.0)"
    );
    assert_eq!(
        doc["snapshots"]["widget@1.0.0(engine@1.0.0)"]["dependencies"]["engine"],
        "1.0.0"
    );
    assert!(doc["snapshots"].get("widget@1.0.0(engine@2.0.0)").is_none());
}

#[test]
fn repairs_a_required_extension_in_each_consumers_peer_scope() {
    use md5::{Digest, Md5};

    let extension = json!({"host@1.0.0":{"dependencies":{"addon":"1.0.0"}}});
    let overrides = json!({"host@1>addon":"2.0.0"});
    let cfg =
        WorkspaceConfig::from_pnpm(&json!({"overrides":overrides,"packageExtensions":extension}))
            .unwrap();
    let manifests = BTreeMap::from([
        (".".into(), json!({})),
        ("a".into(), json!({"dependencies":{"host":"1.0.0"}})),
        ("b".into(), json!({"dependencies":{"host":"1.0.0"}})),
    ]);
    let ctx = RepairContext {
        manifests: &manifests,
        configuration: &cfg,
        patches: &BTreeMap::new(),
        parents: &[],
        registry: None,
        no_orphans: false,
    };
    let mut doc = json!({
        "lockfileVersion":"9.0", "overrides":overrides,
        "packageExtensionsChecksum":format!("{:x}",Md5::digest(extension.to_string())),
        "importers":{".":{}}, "packages":{}, "snapshots":{}
    });
    for name in [
        "addon@1.0.0",
        "addon@2.0.0",
        "host@1.0.0",
        "ui@1.0.0",
        "ui@2.0.0",
    ] {
        doc["packages"][name] = json!({"resolution":{"integrity":"sha512-example"}});
    }
    for name in ["addon@2.0.0", "host@1.0.0"] {
        doc["packages"][name]["peerDependencies"] = json!({"ui":"*"});
    }
    for (app, ui) in [("a", "1.0.0"), ("b", "2.0.0")] {
        let host = format!("1.0.0(ui@{ui})");
        doc["importers"][app] =
            json!({"dependencies":{"host":{"specifier":"1.0.0","version":host}}});
        doc["snapshots"][format!("host@{host}")] = json!({"dependencies":{"ui":ui}});
        doc["snapshots"][format!("addon@2.0.0(ui@{ui})")] = json!({"dependencies":{"ui":ui}});
        doc["snapshots"][format!("ui@{ui}")] = json!({});
    }
    doc["snapshots"]["addon@1.0.0"] = json!({});
    doc["snapshots"]["host@1.0.0(ui@1.0.0)"]["dependencies"]["addon"] = "1.0.0".into();
    let run = |d: &Value| repair(&serde_saphyr::to_string(d).unwrap(), &ctx);
    let result = run(&doc).unwrap();
    let mut expected = doc.clone();
    for ui in ["1.0.0", "2.0.0"] {
        expected["snapshots"][format!("host@1.0.0(ui@{ui})")]["dependencies"]["addon"] =
            format!("2.0.0(ui@{ui})").into();
    }
    assert_eq!(result.project(), Some(&expected));
    let output = result.to_yaml(locksmith::FormatOptions::default()).unwrap();
    assert_eq!(
        repair(&output, &ctx)
            .unwrap()
            .to_yaml(locksmith::FormatOptions::default())
            .unwrap(),
        output
    );

    let mut missing = doc.clone();
    missing["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("addon@2.0.0(ui@2.0.0)");
    assert!(
        matches!(run(&missing),Err(LockfileError::ResolutionRequired { path, .. }) if path==["snapshots","host@1.0.0(ui@2.0.0)","addon"])
    );

    doc["packages"]["plugin@1.0.0"] = json!({"resolution":{},"peerDependencies":{"addon":"*"}});
    doc["snapshots"]["plugin@1.0.0(addon@1.0.0)"] = json!({"dependencies":{"addon":"1.0.0"}});
    doc["snapshots"]["host@1.0.0(ui@1.0.0)"]["dependencies"]["plugin"] =
        "1.0.0(addon@1.0.0)".into();
    assert!(
        matches!(run(&doc),Err(LockfileError::ResolutionRequired { path, .. }) if path==["snapshots","host@1.0.0(ui@1.0.0)","plugin"])
    );
}

#[test]
fn unreachable_extension_dependencies_are_preserved_with_or_without_a_donor() {
    use md5::{Digest, Md5};
    let extensions = json!({"host@1.0.0":{"dependencies":{"addon":"1.0.0"}}});
    let overrides = json!({"host@1>addon":"2.0.0"});
    let config =
        WorkspaceConfig::from_pnpm(&json!({"overrides":overrides,"packageExtensions":extensions}))
            .unwrap();
    let manifests = BTreeMap::from([(".".into(), json!({}))]);
    let mut doc = json!({"lockfileVersion":"9.0","overrides":overrides,"packageExtensionsChecksum":format!("{:x}",Md5::digest(extensions.to_string())),
        "importers":{".":{}},"packages":{"host@1.0.0":{"resolution":{}},"addon@1.0.0":{"resolution":{}}},
        "snapshots":{"host@1.0.0":{"dependencies":{"addon":"1.0.0"}},"addon@1.0.0":{}}});
    for donor in [false, true] {
        if donor {
            doc["packages"]["addon@2.0.0"] = json!({"resolution":{}});
            doc["snapshots"]["addon@2.0.0"] = json!({});
        }
        let source = doc.to_string();
        let result = repair(
            &source,
            &RepairContext {
                manifests: &manifests,
                configuration: &config,
                patches: &BTreeMap::new(),
                parents: &[],
                registry: None,
                no_orphans: false,
            },
        )
        .unwrap();
        assert_eq!(
            result.to_yaml(locksmith::FormatOptions::default()).unwrap(),
            source
        );
    }
}

#[test]
fn repair_recovers_patched_snapshot_with_normalized_patch_path() {
    use sha2::{Digest, Sha256};

    let patch_body = "diff --git a/index.js b/index.js\n";
    let hash = format!("{:x}", Sha256::digest(patch_body.as_bytes()));
    let patch_cfg =
        WorkspaceConfig::from_pnpm(&json!({"patchedDependencies": {"pkg": "./patches/a.patch"}}))
            .unwrap();
    let patches = BTreeMap::from([("./patches/a.patch".into(), patch_body.to_owned())]);
    let current = json!({
        "lockfileVersion": "9.0",
        "patchedDependencies": {"pkg": {"hash": hash, "path": "./patches/a.patch"}},
        "importers": {".": {"dependencies": {"pkg": {"specifier": "1.0.0", "version": format!("1.0.0(patch_hash={hash})")}}}},
        "packages": {"pkg@1.0.0": {"resolution": {"integrity": "sha512-pkg"}}},
        "snapshots": {}
    });
    let parent_doc = json!({
        "lockfileVersion": "9.0",
        "patchedDependencies": {"pkg": {"hash": hash, "path": "patches/a.patch"}},
        "importers": {".": {"dependencies": {"pkg": {"specifier": "1.0.0", "version": format!("1.0.0(patch_hash={hash})")}}}},
        "packages": {"pkg@1.0.0": {"resolution": {"integrity": "sha512-pkg"}}},
        "snapshots": {format!("pkg@1.0.0(patch_hash={hash})"): {"dependencies": {"leaf": "1.0.0"}}}
    });
    let leaf_manifests = BTreeMap::from([(".".into(), json!({"dependencies": {"pkg": "1.0.0"}}))]);
    let mut parent_full = parent_doc;
    parent_full["packages"]["leaf@1.0.0"] = json!({"resolution": {"integrity": "sha512-leaf"}});
    parent_full["snapshots"]["leaf@1.0.0"] = json!({});
    let parent = Lockfile::parse(&parent_full.to_string()).unwrap();
    let repaired = repair(
        &current.to_string(),
        &RepairContext {
            manifests: &leaf_manifests,
            configuration: &patch_cfg,
            patches: &patches,
            parents: &[(&parent, &patch_cfg)],
            registry: None,
            no_orphans: false,
        },
    )
    .unwrap();
    assert!(
        repaired.project().unwrap()["snapshots"]
            .get(format!("pkg@1.0.0(patch_hash={hash})"))
            .is_some()
    );
}

#[test]
fn an_optional_override_cannot_authorize_a_production_extension_pin() {
    let extensions = json!({"host":{"dependencies":{"leaf":"^1"}}});
    for rule in ["host>leaf:optional", "host>leaf@^1:optional"] {
        let overrides = json!({rule:"2.0.0"});
        let cfg = WorkspaceConfig::from_pnpm_version(
            &json!({"overrides":overrides,"packageExtensions":extensions}),
            &"12.29.0".parse().unwrap(),
        )
        .unwrap();
        let context = RepairContext {
            manifests: &BTreeMap::from([(".".into(), json!({"dependencies":{"host":"1.0.0"}}))]),
            configuration: &cfg,
            patches: &BTreeMap::new(),
            parents: &[],
            registry: None,
            no_orphans: false,
        };
        // pnpm 12's checksum for the production extension above.
        let mut doc = json!({
            "lockfileVersion":"9.0","overrides":overrides,
            "packageExtensionsChecksum":"sha256-7h3c0FNBcVHnmglI5rGAy7PIOvJQqh6Zn0p0D/V1ynw=",
            "importers":{".":{"dependencies":{"host":{"specifier":"1.0.0","version":"1.0.0"}}}},
            "packages":{"host@1.0.0":{"resolution":{}},"leaf@1.0.0":{"resolution":{}},"leaf@2.0.0":{"resolution":{}}},
            "snapshots":{"host@1.0.0":{"dependencies":{"leaf":"1.0.0"}},"leaf@1.0.0":{},"leaf@2.0.0":{}}
        });
        assert_eq!(
            repair(&doc.to_string(), &context).unwrap().project(),
            Some(&doc)
        );
        doc["snapshots"]["host@1.0.0"]["dependencies"]["leaf"] = "2.0.0".into();
        assert!(matches!(
            repair(&doc.to_string(), &context),
            Err(LockfileError::ResolutionRequired {
                request: Some(_),
                ..
            })
        ));
    }
}

#[test]
fn repair_checks_snapshot_groups_and_peer_evidence_before_rewriting_extensions() {
    use locksmith::{RegistryMetadata, RegistryRequest};
    use sha2::{Digest, Sha256};
    let extensions = json!({"host":{"dependencies":{"leaf":"^1"}}});
    let overrides = json!({"host>leaf:prod":"2.0.0"});
    let cfg = WorkspaceConfig::from_pnpm_version(
        &json!({"overrides":overrides,"packageExtensions":extensions}),
        &"12.29.0".parse().unwrap(),
    )
    .unwrap();
    let integrity = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    let mut registry = RegistryMetadata::default();
    registry.insert(
        &RegistryRequest::Manifest { name:"host".into(), version:"1.0.0".into() },
        json!({"name":"host","version":"1.0.0","dist":{"integrity":integrity,"tarball":"https://example.org/host.tgz"}}),
        "https://example.org/", false,
    ).unwrap();
    let context = RepairContext {
        manifests: &BTreeMap::from([(".".into(), json!({"dependencies":{"host":"1.0.0"}}))]),
        configuration: &cfg,
        patches: &BTreeMap::new(),
        parents: &[],
        registry: Some(&registry),
        no_orphans: false,
    };
    let mut doc = json!({
        "lockfileVersion":"9.0","overrides":overrides,
        "packageExtensionsChecksum":"sha256-7h3c0FNBcVHnmglI5rGAy7PIOvJQqh6Zn0p0D/V1ynw=",
        "importers":{".":{"dependencies":{"host":{"specifier":"1.0.0","version":"1.0.0"}}}},
        "packages":{"host@1.0.0":{"resolution":{"integrity":integrity}},"leaf@1.0.0":{"resolution":{}},"leaf@2.0.0":{"resolution":{}}},
        "snapshots":{"host@1.0.0":{"dependencies":{"leaf":"2.0.0"}},"leaf@1.0.0":{},"leaf@2.0.0":{}}
    });
    assert_eq!(
        repair(&doc.to_string(), &context).unwrap().project(),
        Some(&doc)
    );
    let mut duplicate = doc.clone();
    duplicate["snapshots"]["host@1.0.0"]["optionalDependencies"] = json!({"leaf":"1.0.0"});
    assert!(matches!(
        repair(&duplicate.to_string(), &context),
        Err(LockfileError::ResolutionRequired { request: None, path, .. })
            if path == ["snapshots", "host@1.0.0", "leaf"]
    ));
    doc["packages"]["leaf@2.0.0"]["resolution"]["integrity"] = integrity.into();
    doc["snapshots"]["host@1.0.0"]["dependencies"]["leaf"] = "1.0.0".into();
    let repaired = repair(&doc.to_string(), &context).unwrap();
    assert_eq!(
        repaired.project().unwrap()["snapshots"]["host@1.0.0"]["dependencies"]["leaf"],
        "2.0.0"
    );
    let hash = format!("{:x}", Sha256::digest("leaf@1.0.0"));
    let version = format!("1.0.0({})", &hash[..32]);
    let instance = format!("host@{version}");
    doc["importers"]["."]["dependencies"]["host"]["version"] = version.into();
    doc["packages"]["host@1.0.0"]["peerDependencies"] = json!({"leaf":"*"});
    doc["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove("host@1.0.0");
    doc["snapshots"][&instance] = json!({"dependencies":{"leaf":"1.0.0"}});
    let result = repair(&doc.to_string(), &context);
    assert!(
        matches!(&result, Err(LockfileError::ResolutionRequired { request: None, path, .. })
            if path == &["snapshots", "host@1.0.0", "leaf"]),
        "the lock has peer metadata missing from the publication: {result:?}"
    );

    // With matching metadata the digest binds leaf@1, even though the
    // ordinary override would otherwise select leaf@2.
    let mut peer_registry = RegistryMetadata::default();
    peer_registry
        .insert(
            &RegistryRequest::Manifest {
                name: "host".into(),
                version: "1.0.0".into(),
            },
            json!({"name":"host","version":"1.0.0","peerDependencies":{"leaf":"*"},
            "dist":{"integrity":integrity,"tarball":"https://example.org/host.tgz"}}),
            "https://example.org/",
            false,
        )
        .unwrap();
    let context = RepairContext {
        registry: Some(&peer_registry),
        ..context
    };
    assert_eq!(
        repair(&doc.to_string(), &context).unwrap().project(),
        Some(&doc)
    );

    // A digest for a different provider cannot authorize rewriting this edge.
    let mismatched = format!("{:x}", Sha256::digest("leaf@2.0.0"));
    let version = format!("1.0.0({})", &mismatched[..32]);
    let other = format!("host@{version}");
    doc["importers"]["."]["dependencies"]["host"]["version"] = version.into();
    doc["snapshots"][&other] = doc["snapshots"]
        .as_object_mut()
        .unwrap()
        .remove(&instance)
        .unwrap();
    let result = repair(&doc.to_string(), &context);
    assert!(
        matches!(&result, Err(LockfileError::ResolutionRequired { request: None, path, .. })
            if path == &["snapshots", other.as_str(), "leaf"]),
        "a published ordinary edge cannot change under an unverified peer hash: {result:?}"
    );
}

#[test]
fn repair_retains_a_fixed_ordinary_tag_only_with_its_recorded_peer_binding() {
    let extensions = json!({"host":{"dependencies":{"leaf":"^1"}}});
    let overrides = json!({"host>leaf:prod":"latest"});
    let cfg = WorkspaceConfig::from_pnpm_version(
        &json!({"overrides":overrides,"packageExtensions":extensions,"autoInstallPeers":false}),
        &"12.29.0".parse().unwrap(),
    )
    .unwrap();
    for (host, external) in [
        ("host@1.0.0(a@1.0.0)", false),
        ("host@1.0.0(a@1.0.0)(leaf@1.0.0)", true),
        // pnpm 12.29 encodes the same two provider sets at peersSuffixMaxLength: 4.
        ("host@1.0.0(d0d44043b0c3a8f48821779854a87e23)", false),
        ("host@1.0.0(4e45d1a11ef755262dc62c70e6286b4c)", true),
    ] {
        let mut dependencies = json!({"a":{"specifier":"1.0.0","version":"1.0.0"},"host":{"specifier":"1.0.0","version":host.strip_prefix("host@").unwrap()}});
        let mut declared = json!({"host":"1.0.0","a":"1.0.0"});
        if external {
            dependencies["leaf"] = json!({"specifier":"1.0.0","version":"1.0.0"});
            declared["leaf"] = json!("1.0.0");
        }
        let context = RepairContext {
            manifests: &BTreeMap::from([(".".into(), json!({"dependencies":declared}))]),
            configuration: &cfg,
            patches: &BTreeMap::new(),
            parents: &[],
            registry: None,
            no_orphans: false,
        };
        let mut doc = json!({"lockfileVersion":"9.0","settings":{"autoInstallPeers":false,"excludeLinksFromLockfile":false},
            "overrides":overrides,"packageExtensionsChecksum":"sha256-7h3c0FNBcVHnmglI5rGAy7PIOvJQqh6Zn0p0D/V1ynw=",
            "importers":{".":{"dependencies":dependencies}},
            "packages":{"host@1.0.0":{"resolution":{},"peerDependencies":{"a":"*","leaf":"*"}},"a@1.0.0":{"resolution":{}},"leaf@1.0.0":{"resolution":{}},"leaf@2.0.0":{"resolution":{}}},
            "snapshots":{host:{"dependencies":{"a":"1.0.0","leaf":"1.0.0"}},"a@1.0.0":{},"leaf@1.0.0":{},"leaf@2.0.0":{}}});
        let source = doc.to_string();
        assert_eq!(
            repair(&source, &context)
                .unwrap()
                .to_yaml(Default::default())
                .unwrap(),
            source
        );
        if external {
            doc["snapshots"][host]["dependencies"]["leaf"] = "2.0.0".into();
            assert!(matches!(
                repair(&doc.to_string(), &context),
                Err(LockfileError::ResolutionRequired { .. })
            ));
        }
        doc["snapshots"][host]["dependencies"]
            .as_object_mut()
            .unwrap()
            .remove("leaf");
        assert!(matches!(
            repair(&doc.to_string(), &context),
            Err(LockfileError::ResolutionRequired { .. })
        ));
    }
}

#[test]
fn a_shared_flattened_root_adopts_the_resolved_deduplicated_body() {
    let current = json!({
        "lockfileVersion":"9.0",
        "settings":{"autoInstallPeers":true,"dedupePeers":true,"excludeLinksFromLockfile":false},
        "importers":{
            ".":{},
            "app-a":{"dependencies":{
                "bridge":{"specifier":"1.0.0","version":"1.0.0(widget@1.0.0)"},
                "engine":{"specifier":"1.0.0","version":"1.0.0"}
            }},
            "app-b":{"dependencies":{
                "bridge":{"specifier":"1.0.0","version":"1.0.0(widget@1.0.0)"},
                "engine":{"specifier":"1.0.0","version":"1.0.0"}
            }}
        },
        "packages":{
            "bridge@1.0.0":{"resolution":{"integrity":"sha512-bridge"},"peerDependencies":{"widget":"^1"}},
            "widget@1.0.0":{"resolution":{"integrity":"sha512-widget"},"peerDependencies":{"engine":"*"}},
            "engine@1.0.0":{"resolution":{"integrity":"sha512-one"}},
            "engine@2.0.0":{"resolution":{"integrity":"sha512-two"}}
        },
        "snapshots":{
            "bridge@1.0.0(widget@1.0.0)":{"dependencies":{"widget":"1.0.0(engine@1.0.0)"}},
            "widget@1.0.0(engine@1.0.0)":{"dependencies":{"engine":"1.0.0"}},
            "engine@1.0.0":{},
            "engine@2.0.0":{}
        }
    });
    let manifests = BTreeMap::from([
        (
            ".".into(),
            json!({"private":true,"packageManager":"pnpm@12.30.1"}),
        ),
        (
            "app-a".into(),
            json!({"name":"app-a","dependencies":{"bridge":"1.0.0","engine":"2.0.0"}}),
        ),
        (
            "app-b".into(),
            json!({"name":"app-b","dependencies":{"bridge":"1.0.0","engine":"1.0.0"}}),
        ),
    ]);
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"autoInstallPeers":true,"dedupePeers":true,"pmOnFail":"ignore"}),
        &"12.30.1".parse().unwrap(),
    )
    .unwrap();
    let context = RepairContext {
        manifests: &manifests,
        configuration: &config,
        patches: &BTreeMap::new(),
        parents: &[],
        registry: None,
        no_orphans: true,
    };
    let repaired = repair(&current.to_string(), &context).unwrap();
    repaired
        .validate(locksmith::ValidateOptions {
            no_orphans: true,
            ..Default::default()
        })
        .unwrap();
    assert!(locksmith::inspect_peers(&repaired, &config.peer_rules, Some(&manifests)).is_empty());
    let doc = repaired.project().unwrap();
    for (id, engine) in [("app-a", "2.0.0"), ("app-b", "1.0.0")] {
        assert_eq!(
            doc["importers"][id]["dependencies"]["engine"]["version"],
            engine
        );
        assert_eq!(
            doc["importers"][id]["dependencies"]["bridge"]["version"],
            "1.0.0(widget@1.0.0)"
        );
    }
    assert_eq!(
        doc["snapshots"]["bridge@1.0.0(widget@1.0.0)"]["dependencies"]["widget"],
        "1.0.0(engine@2.0.0)"
    );
    assert_eq!(
        doc["snapshots"]["widget@1.0.0(engine@2.0.0)"]["dependencies"]["engine"],
        "2.0.0"
    );
    assert!(doc["snapshots"].get("widget@1.0.0(engine@1.0.0)").is_none());
    assert_eq!(
        repair(&repaired.to_yaml(Default::default()).unwrap(), &context)
            .unwrap()
            .project(),
        Some(doc)
    );
}

#[test]
fn distinct_peer_contexts_of_shared_roots_are_preserved() {
    let old_bridge = "1.0.0(widget@1.0.0(engine@1.0.0))";
    let current = json!({
        "lockfileVersion":"9.0",
        "settings":{"autoInstallPeers":true,"dedupePeers":false,"excludeLinksFromLockfile":false},
        "importers":{
            ".":{},
            "app-a":{"dependencies":{
                "bridge":{"specifier":"1.0.0","version":old_bridge},
                "engine":{"specifier":"1.0.0","version":"1.0.0"}
            }},
            "app-b":{"dependencies":{
                "bridge":{"specifier":"1.0.0","version":old_bridge},
                "engine":{"specifier":"1.0.0","version":"1.0.0"}
            }}
        },
        "packages":{
            "bridge@1.0.0":{"resolution":{"integrity":"sha512-bridge"},"peerDependencies":{"widget":"^1"}},
            "widget@1.0.0":{"resolution":{"integrity":"sha512-widget"},"peerDependencies":{"engine":"*"}},
            "engine@1.0.0":{"resolution":{"integrity":"sha512-one"}},
            "engine@2.0.0":{"resolution":{"integrity":"sha512-two"}}
        },
        "snapshots":{
            format!("bridge@{old_bridge}"):{"dependencies":{"widget":"1.0.0(engine@1.0.0)"}},
            "widget@1.0.0(engine@1.0.0)":{"dependencies":{"engine":"1.0.0"}},
            "engine@1.0.0":{},
            "engine@2.0.0":{}
        }
    });
    let manifests = BTreeMap::from([
        (
            ".".into(),
            json!({"private":true,"packageManager":"pnpm@12.30.1"}),
        ),
        (
            "app-a".into(),
            json!({"name":"app-a","dependencies":{"bridge":"1.0.0","engine":"2.0.0"}}),
        ),
        (
            "app-b".into(),
            json!({"name":"app-b","dependencies":{"bridge":"1.0.0","engine":"1.0.0"}}),
        ),
    ]);
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"autoInstallPeers":true,"dedupePeers":false,"pmOnFail":"ignore"}),
        &"12.30.1".parse().unwrap(),
    )
    .unwrap();
    let context = RepairContext {
        manifests: &manifests,
        configuration: &config,
        patches: &BTreeMap::new(),
        parents: &[],
        registry: None,
        no_orphans: true,
    };
    let repaired = repair(&current.to_string(), &context).unwrap();
    repaired
        .validate(locksmith::ValidateOptions {
            no_orphans: true,
            ..Default::default()
        })
        .unwrap();
    assert!(locksmith::inspect_peers(&repaired, &config.peer_rules, Some(&manifests)).is_empty());
    let doc = repaired.project().unwrap();
    let new_bridge = "1.0.0(widget@1.0.0(engine@2.0.0))";
    assert_eq!(
        doc["importers"]["app-a"]["dependencies"]["bridge"]["version"],
        new_bridge
    );
    assert_eq!(
        doc["importers"]["app-b"]["dependencies"]["bridge"]["version"],
        old_bridge
    );
    for (id, engine) in [("app-a", "2.0.0"), ("app-b", "1.0.0")] {
        assert_eq!(
            doc["importers"][id]["dependencies"]["engine"]["version"],
            engine
        );
    }
    assert_eq!(
        doc["snapshots"][format!("bridge@{old_bridge}")]["dependencies"]["widget"],
        "1.0.0(engine@1.0.0)"
    );
    assert_eq!(
        doc["snapshots"][format!("bridge@{new_bridge}")]["dependencies"]["widget"],
        "1.0.0(engine@2.0.0)"
    );
    for (key, engine) in [
        ("widget@1.0.0(engine@1.0.0)", "1.0.0"),
        ("widget@1.0.0(engine@2.0.0)", "2.0.0"),
    ] {
        assert_eq!(doc["snapshots"][key]["dependencies"]["engine"], engine);
    }
    assert_eq!(
        repair(&repaired.to_yaml(Default::default()).unwrap(), &context)
            .unwrap()
            .project(),
        Some(doc)
    );
}

#[test]
fn v13_repair_updates_a_below_selection_with_an_unchanged_body() {
    let current = json!({
        "lockfileVersion":"13.0",
        "settings":{
            "autoDedupe":false,"autoInstallPeers":true,"dedupeInjectedDeps":true,
            "dedupePeerDependents":true,"dedupePeers":true,"excludeLinksFromLockfile":false,
            "linkWorkspacePackages":false
        },
        "projects":{
            ".":{"dependencies":{"bridge":"1.0.0","engine":"1.0.0"}},
            "witness":{"dependencies":{"engine":"2.0.0"}}
        },
        "packages":{
            "bridge@1.0.0":{
                "integrity":"sha512-bridge",
                "dependencies":{"mid":"1.0.0"},
                "peerDependencies":{"widget":{"version":"1.0.0","below":true}}
            },
            "mid@1.0.0":{
                "integrity":"sha512-mid",
                "peerDependencies":{"widget":{"specifier":"^1","version":"1.0.0"}}
            },
            "widget@1.0.0":{
                "integrity":"sha512-widget",
                "peerDependencies":{"engine":{"specifier":"*","version":"1.0.0"}}
            },
            "engine@1.0.0":{"integrity":"sha512-one"},
            "engine@2.0.0":{"integrity":"sha512-two"}
        }
    });
    let manifests = BTreeMap::from([
        (
            ".".into(),
            json!({"dependencies":{"bridge":"1.0.0","engine":"2.0.0"}}),
        ),
        ("witness".into(), json!({"dependencies":{"engine":"2.0.0"}})),
    ]);
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"lockfile":{"format":"v13"},"autoInstallPeers":true,"dedupePeers":true}),
        &"12.29.0".parse().unwrap(),
    )
    .unwrap();
    let context = RepairContext {
        manifests: &manifests,
        configuration: &config,
        patches: &BTreeMap::new(),
        parents: &[],
        registry: None,
        no_orphans: true,
    };
    let repaired = repair(&current.to_string(), &context).unwrap();
    repaired
        .validate(locksmith::ValidateOptions {
            no_orphans: true,
            ..Default::default()
        })
        .unwrap();
    let doc = repaired.project().unwrap();
    assert_eq!(
        doc["importers"]["."]["dependencies"]["engine"]["version"],
        "2.0.0"
    );
    assert_eq!(
        doc["importers"]["."]["dependencies"]["bridge"]["version"],
        "1.0.0(widget@1.0.0)"
    );
    assert_eq!(
        doc["snapshots"]["bridge@1.0.0(widget@1.0.0)"]["dependencies"]["mid"],
        "1.0.0(widget@1.0.0)"
    );
    assert_eq!(
        doc["snapshots"]["mid@1.0.0(widget@1.0.0)"]["dependencies"]["widget"],
        "1.0.0(engine@2.0.0)"
    );
    assert_eq!(
        doc["snapshots"]["widget@1.0.0(engine@2.0.0)"]["dependencies"]["engine"],
        "2.0.0"
    );
    assert!(doc["snapshots"].get("widget@1.0.0(engine@1.0.0)").is_none());
    let yaml = repaired.to_yaml(Default::default()).unwrap();
    assert_eq!(Lockfile::parse(&yaml).unwrap().project(), Some(doc));
    assert_eq!(
        repair(&yaml, &context)
            .unwrap()
            .to_yaml(Default::default())
            .unwrap(),
        yaml
    );
}

#[test]
fn v13_repair_rebinds_an_optional_peer_without_a_specifier() {
    let current = json!({
        "lockfileVersion":"13.0",
        "settings":{
            "autoDedupe":false,"autoInstallPeers":true,"dedupeInjectedDeps":true,
            "dedupePeerDependents":true,"dedupePeers":true,"excludeLinksFromLockfile":false,
            "linkWorkspacePackages":false
        },
        "projects":{
            ".":{"dependencies":{"bridge":"1.0.0","engine":"1.0.0"}},
            "witness":{"dependencies":{"engine":"2.0.0"}}
        },
        "packages":{
            "bridge@1.0.0":{
                "integrity":"sha512-bridge",
                "dependencies":{"mid":"1.0.0"},
                "peerDependencies":{"engine":{"version":"1.0.0","optional":true}}
            },
            "mid@1.0.0":{
                "integrity":"sha512-mid",
                "peerDependencies":{"widget":{"specifier":"^1","version":"1.0.0"}}
            },
            "widget@1.0.0":{
                "integrity":"sha512-widget",
                "peerDependencies":{"engine":{"specifier":"*","version":"1.0.0"}}
            },
            "engine@1.0.0":{"integrity":"sha512-one"},
            "engine@2.0.0":{"integrity":"sha512-two"}
        }
    });
    let manifests = BTreeMap::from([
        (
            ".".into(),
            json!({"dependencies":{"bridge":"1.0.0","engine":"2.0.0"}}),
        ),
        ("witness".into(), json!({"dependencies":{"engine":"2.0.0"}})),
    ]);
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"lockfile":{"format":"v13"},"autoInstallPeers":true,"dedupePeers":true}),
        &"12.29.0".parse().unwrap(),
    )
    .unwrap();
    let context = RepairContext {
        manifests: &manifests,
        configuration: &config,
        patches: &BTreeMap::new(),
        parents: &[],
        registry: None,
        no_orphans: true,
    };
    let repaired = repair(&current.to_string(), &context).unwrap();
    repaired
        .validate(locksmith::ValidateOptions {
            no_orphans: true,
            ..Default::default()
        })
        .unwrap();
    let doc = repaired.project().unwrap();
    assert_eq!(
        doc["importers"]["."]["dependencies"]["bridge"]["version"],
        "1.0.0(engine@2.0.0)"
    );
    assert_eq!(
        doc["snapshots"]["bridge@1.0.0(engine@2.0.0)"]["optionalDependencies"]["engine"],
        "2.0.0"
    );
    assert_eq!(
        doc["snapshots"]["mid@1.0.0(widget@1.0.0)"]["dependencies"]["widget"],
        "1.0.0(engine@2.0.0)"
    );
    assert_eq!(
        doc["snapshots"]["widget@1.0.0(engine@2.0.0)"]["dependencies"]["engine"],
        "2.0.0"
    );
    assert!(doc["snapshots"].get("bridge@1.0.0(engine@1.0.0)").is_none());
    assert!(doc["snapshots"].get("widget@1.0.0(engine@1.0.0)").is_none());
    let yaml = repaired.to_yaml(Default::default()).unwrap();
    assert_eq!(Lockfile::parse(&yaml).unwrap().project(), Some(doc));
    assert_eq!(
        repair(&yaml, &context)
            .unwrap()
            .to_yaml(Default::default())
            .unwrap(),
        yaml
    );
}

#[test]
fn v13_retargeting_to_an_existing_snapshot_checks_newly_reachable_references() {
    let manifests = BTreeMap::from([
        (".".into(), json!({"dependencies":{"outer":"1.0.0"}})),
        (
            "app".into(),
            json!({"dependencies":{
                "outer":"1.0.0","adapter":"1.0.0","host":"2.0.0","plugin":"1.0.0"
            }}),
        ),
    ]);
    let adapter = json!({"version":"2.0.0","with":{"engine":"1.0.0"}});
    let mut full = json!({
        "lockfileVersion":"13.0","projects":manifests,
        "packages":{
            "outer@1.0.0":{"integrity":"sha512-outer","peerDependencies":{"adapter":"*"},"snapshots":[
                {"peerDependencies":{"adapter":{"version":"1.0.0"}}},
                {"peerDependencies":{"adapter":adapter},"dependencies":{"inner":"1.0.0"}}
            ]},
            "adapter@1.0.0":{"integrity":"sha512-first"},
            "adapter@2.0.0":{"integrity":"sha512-second",
                "peerDependencies":{"engine":{"specifier":"*","version":"1.0.0"}}},
            "engine@1.0.0":{"integrity":"sha512-engine"},
            "inner@1.0.0":{"integrity":"sha512-inner","dependencies":{"host":"1.0.0","plugin":"1.0.0"}},
            "host@1.0.0":{"integrity":"sha512-one"},
            "host@2.0.0":{"integrity":"sha512-two"},
            PLUGIN:{"integrity":"sha512-plugin","peerDependencies":{"host":"*"},"snapshots":[
                {"peerDependencies":{"host":{"version":"1.0.0"}}},
                {"peerDependencies":{"host":{"version":"2.0.0"}}}
            ]}
        }
    });
    full["projects"]["."]["dependencies"]["outer"] =
        json!({"specifier":"1.0.0","with":{"adapter":adapter}});
    let parent = parse_branch(&full);
    let outer = |lock: &Lockfile| {
        lock.project().unwrap()["importers"]["."]["dependencies"]["outer"]["version"].clone()
    };
    assert_eq!(outer(&parent), "1.0.0(adapter@2.0.0(engine@1.0.0))");

    // Adapter 2 has only one engine, so its selector is redundant on the
    // package. The importer retains the nested selector. Without a literal
    // match it initially falls back to outer's first instance, hiding inner.
    let mut damaged = without_plugin_variant(full, Some(0));
    damaged["packages"]["outer@1.0.0"]["snapshots"][1]["peerDependencies"]["adapter"]
        .as_object_mut()
        .unwrap()
        .remove("with");
    let fallback = parse_branch(&damaged);
    assert_eq!(outer(&fallback), "1.0.0(adapter@1.0.0)");
    assert_eq!(
        fallback.project().unwrap()["snapshots"]["inner@1.0.0"]["dependencies"]["plugin"],
        "1.0.0(host@2.0.0)"
    );
    fallback.validate(Default::default()).unwrap();

    // Both outer instances exist and inner's wrong plugin still resolves.
    // No missing target forces a walk after the importer changes its pin.
    let repaired = repair_v13(&damaged, &manifests, &[&parent]).unwrap();
    assert_eq!(outer(&repaired), outer(&parent));
    assert_eq!(
        repaired.project().unwrap()["snapshots"]["inner@1.0.0"]["dependencies"]["plugin"],
        "1.0.0(host@1.0.0)"
    );
    assert!(repaired.documents_equal(&parent));
}
