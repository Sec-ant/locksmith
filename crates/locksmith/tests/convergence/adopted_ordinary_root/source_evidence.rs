use super::{OLD, PLUGIN, Scenario, Source, parse, run_sources, workspace};
use locksmith::LockfileError;
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug)]
enum Evidence {
    OldLinkedChild,
    NewLinkedChild,
    LinkedAlias,
    RetainedOwnerOnly,
    NewPeer,
    OptionalPeer,
    OldUnbound,
    OrdinaryFallback,
    DifferentProvider,
    LinkedProvider,
}

fn edge_case(installed: bool, case: Evidence) -> Source {
    let (lock, mut manifests) = workspace(installed, Scenario::Shared);
    let mut d = lock.project().unwrap().clone();
    let old = OLD;
    let plugin = format!("plugin@{PLUGIN}");
    // This unchanged reader keeps the plugin's engine context even in the
    // sources where utility uses a plain dependency or a workspace link.
    let reader = "1.0.0(engine@2.0.0)";
    d["packages"]["reader@1.0.0"] =
        json!({"resolution":{"integrity":"sha512-reader"},"peerDependencies":{"engine":"^2"}});
    d["snapshots"][format!("reader@{reader}")] = json!({"dependencies":{"engine":"2.0.0"}});
    d["snapshots"][&plugin]["dependencies"]["reader"] = reader.into();
    match case {
        Evidence::OldLinkedChild
        | Evidence::NewLinkedChild
        | Evidence::LinkedAlias
        | Evidence::LinkedProvider => {
            let package = if matches!(case, Evidence::LinkedProvider) {
                "engine"
            } else {
                "utility"
            };
            manifests.insert(
                "packages/local".into(),
                json!({"name":package,"version":"2.0.0"}),
            );
            d["importers"]["packages/local"] = json!({});
            if matches!(case, Evidence::LinkedAlias) {
                manifests.get_mut("node-cli").unwrap()["dependencies"]["my-utility"] =
                    "workspace:utility@*".into();
                d["importers"]["node-cli"]["dependencies"]["my-utility"] =
                    json!({"specifier":"workspace:utility@*","version":"link:../packages/local"});
            } else if matches!(case, Evidence::LinkedProvider) {
                replace_old(
                    &mut d,
                    old,
                    "1.0.0(engine@packages+local)",
                    json!({"dependencies":{"engine":"link:packages/local"}}),
                );
            } else if matches!(case, Evidence::NewLinkedChild) == installed {
                d["snapshots"][&plugin]["dependencies"]["utility"] = "link:packages/local".into();
            }
        }
        Evidence::RetainedOwnerOnly if installed => {
            let alt = "1.1.0(engine@2.0.0)";
            d["importers"]["node-cli"]["dependencies"]["plugin"] =
                json!({"specifier":"^1","version":alt});
            d["packages"]["plugin@1.1.0"] = json!({"resolution":{"integrity":"sha512-plugin-new"}});
            d["snapshots"][format!("plugin@{alt}")] = d["snapshots"][&plugin].clone();
            manifests.get_mut("node-cli").unwrap()["dependencies"]["plugin"] = "^1".into();
        }
        Evidence::RetainedOwnerOnly => {
            manifests.get_mut("node-cli").unwrap()["dependencies"]["plugin"] = "^1".into();
            d["importers"]["node-cli"]["dependencies"]["plugin"]["specifier"] = "^1".into();
        }
        Evidence::OptionalPeer => {
            for v in ["1.0.0", "1.1.0"] {
                d["packages"][format!("utility@{v}")]["peerDependenciesMeta"] =
                    json!({"engine":{"optional":true}});
            }
        }
        Evidence::NewPeer | Evidence::OldUnbound | Evidence::OrdinaryFallback => {
            let body = if matches!(case, Evidence::OldUnbound) {
                json!({})
            } else {
                json!({"dependencies":{"engine":"2.0.0"}})
            };
            replace_old(&mut d, old, "1.0.0", body);
            if matches!(case, Evidence::NewPeer) {
                d["packages"]["utility@1.0.0"]
                    .as_object_mut()
                    .unwrap()
                    .remove("peerDependencies");
            }
        }
        Evidence::DifferentProvider => {
            d["packages"]["engine@2.1.0"] =
                json!({"resolution":{"integrity":"sha512-engine-other"}});
            d["snapshots"]["engine@2.1.0"] = json!({});
            replace_old(
                &mut d,
                old,
                "1.0.0(engine@2.1.0)",
                json!({"dependencies":{"engine":"2.1.0"}}),
            );
        }
    }
    let out = parse(d);
    out.validate(Default::default()).unwrap();
    (out, manifests)
}

fn replace_old(d: &mut Value, old: &str, new: &str, body: Value) {
    let snapshots = d["snapshots"].as_object_mut().unwrap();
    snapshots.remove(&format!("utility@{old}")).unwrap();
    for record in snapshots.values_mut() {
        if record["dependencies"]["utility"] == old {
            record["dependencies"]["utility"] = new.into();
        }
    }
    snapshots.insert(format!("utility@{new}"), body);
}

#[track_caller]
fn assert_plugin_conflict(case: Evidence) {
    let result = run_sources(
        edge_case(false, case),
        edge_case(true, case),
        &super::configuration(Scenario::Shared),
    );
    let Err(LockfileError::Conflicts(conflicts)) = result else {
        panic!("expected a shared plugin conflict for {case:?}")
    };
    assert!(
        conflicts
            .iter()
            .any(|c| c.path == ["snapshots", &format!("plugin@{PLUGIN}")]),
        "{case:?}"
    );
}

#[test]
fn every_plugin_owner_and_ordinary_child_must_have_a_matching_installed_source() {
    for case in [
        Evidence::OldLinkedChild,
        Evidence::NewLinkedChild,
        Evidence::LinkedAlias,
        Evidence::RetainedOwnerOnly,
    ] {
        assert_plugin_conflict(case);
    }
}

#[test]
fn a_repaired_range_requires_the_same_previously_bound_required_peer() {
    for case in [
        Evidence::NewPeer,
        Evidence::OptionalPeer,
        Evidence::OldUnbound,
        Evidence::OrdinaryFallback,
        Evidence::DifferentProvider,
        Evidence::LinkedProvider,
    ] {
        assert_plugin_conflict(case);
    }
}

#[test]
fn an_unversioned_directory_peer_cannot_demonstrate_a_range_repair() {
    let source = |installed| {
        let (lock, mut roots) =
            super::workspace_with_engine(installed, Scenario::Shared, "file:packages/local-engine");
        let mut doc = lock.project().unwrap().clone();
        doc["packages"]["engine@file:packages/local-engine"]["resolution"] = json!({"type":"directory","directory":"packages/local-engine","integrity":"sha512-local"});
        doc["importers"]["packages/local-engine"] = json!({});
        roots.insert("packages/local-engine".into(), json!({"name":"engine"}));
        let lock = parse(doc);
        lock.validate(Default::default()).unwrap();
        (lock, roots)
    };
    let err = run_sources(
        source(false),
        source(true),
        &super::configuration(Scenario::Shared),
    )
    .unwrap_err();
    assert!(
        matches!(err,locksmith::LockfileError::Conflicts(cs) if cs.iter().any(|c|c.path[1].starts_with("plugin@")))
    );
}
