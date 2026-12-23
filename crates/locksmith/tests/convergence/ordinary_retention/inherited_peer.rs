mod coexisting_versions;
mod restored_sibling;

use super::super::{change, lock, parse};
use locksmith::{ConflictKind, LockfileError, ValidateOptions, converge};
use serde_json::json;

fn workspace(added: bool, bound: bool, bridge_forwards_peer: bool) -> locksmith::Lockfile {
    let scope = if bound { "(color@1.0.0)" } else { "" };
    let parent = format!("1.0.0{scope}");
    let bridge = if bridge_forwards_peer {
        format!("1.0.0{scope}")
    } else {
        "1.1.0".into()
    };
    let probe = format!("1.0.0{scope}");
    let logger = if added {
        format!("1.1.0{scope}")
    } else {
        "1.0.0".into()
    };
    let sdk_pin = json!({"specifier":"1.0.0","version":parent});
    let mut importer = json!({"dependencies":{"sdk":sdk_pin}});
    if bound {
        importer["dependencies"]["color"] = json!({"specifier":"1.0.0","version":"1.0.0"});
    }
    let mut snapshots = json!({
        format!("sdk@{parent}"): {"dependencies":{"logger":logger,"bridge":bridge}},
        format!("logger@{logger}"): {},
        format!("bridge@{bridge}"): {}
    });
    if bridge_forwards_peer {
        snapshots[format!("bridge@{bridge}")] =
            json!({"dependencies":{"probe":probe},"transitivePeerDependencies":["color"]});
    }
    if added {
        snapshots[format!("logger@{logger}")] =
            json!({"dependencies":{"probe":probe},"transitivePeerDependencies":["color"]});
    }
    if added || bridge_forwards_peer {
        snapshots[format!("sdk@{parent}")]["transitivePeerDependencies"] = json!(["color"]);
        snapshots[format!("probe@{probe}")] = if bound {
            json!({"dependencies":{"color":"1.0.0"}})
        } else {
            json!({})
        };
    }
    if bound {
        snapshots["color@1.0.0"] = json!({});
    }
    let importers = json!({".":{}, "stable":importer, "feature": if added { importer.clone() } else { json!({}) }});
    let graph = lock(importers, snapshots);
    let mut doc = graph.project().unwrap().clone();
    if added || bridge_forwards_peer {
        doc["packages"]["probe@1.0.0"]["peerDependencies"] = json!({"color":"^1"});
        doc["packages"]["probe@1.0.0"]["peerDependenciesMeta"] = json!({"color":{"optional":true}});
    }
    parse(doc)
}

#[test]
fn a_new_importer_reuses_an_immutable_parents_child_when_a_sibling_keeps_its_unbound_peer() {
    for (bound, old_bridge, new_bridge) in [
        (false, true, true),
        (true, true, true),
        (false, true, false),
        (false, false, false),
    ] {
        let baseline = workspace(false, bound, old_bridge);
        let installed = workspace(true, bound, new_bridge);
        let before = json!({});
        let mut after = json!({"dependencies":{"sdk":"1.0.0"}});
        if bound {
            after["dependencies"]["color"] = "1.0.0".into();
        }
        let changes = [change("feature", &before, &after)];
        let result = converge(&baseline, &installed, &changes, Default::default());
        if bound || (old_bridge && !new_bridge) {
            let parent = if bound {
                "sdk@1.0.0(color@1.0.0)"
            } else {
                "sdk@1.0.0"
            };
            assert!(
                matches!(&result,Err(LockfileError::Conflicts(conflicts)) if conflicts.iter().any(|c| c.kind == ConflictKind::SharedDependency && c.path == ["snapshots", parent])),
                "{result:?}"
            );
            // Once the original importer drops the SDK, the installation can
            // keep its complete new assignment without a shared conflict.
            let mut only_new = installed.project().unwrap().clone();
            only_new["importers"]["stable"] = json!({});
            let only_new = parse(only_new);
            let changes = [
                change("feature", &before, &after),
                change("stable", &after, &before),
            ];
            assert!(
                converge(&baseline, &only_new, &changes, Default::default())
                    .unwrap()
                    .documents_equal(&only_new)
            );
            continue;
        }
        let result = result.unwrap();
        let got = result.project().unwrap();
        let old = baseline.project().unwrap();
        assert_eq!(got["snapshots"], old["snapshots"]);
        assert_eq!(got["packages"], old["packages"]);
        assert_eq!(got["importers"]["feature"], got["importers"]["stable"]);
        result
            .validate(ValidateOptions {
                no_orphans: true,
                ..Default::default()
            })
            .unwrap();
        assert!(
            converge(&baseline, &result, &changes, Default::default())
                .unwrap()
                .documents_equal(&result)
        );
    }
}

#[test]
fn a_directory_dependency_does_not_attest_to_the_peers_of_an_immutable_sibling() {
    let source = |added| {
        let graph = workspace(added, false, true);
        let mut doc = graph.project().unwrap().clone();
        doc["snapshots"]["sdk@1.0.0"]["dependencies"]["bridge"] = "file:bridge".into();
        doc["packages"]
            .as_object_mut()
            .unwrap()
            .remove("bridge@1.0.0");
        doc["packages"]["bridge@file:bridge"] =
            json!({"version":"1.0.0","resolution":{"type":"directory","directory":"bridge"}});
        let body = doc["snapshots"]
            .as_object_mut()
            .unwrap()
            .remove("bridge@1.0.0")
            .unwrap();
        doc["snapshots"]["bridge@file:bridge"] = body;
        parse(doc)
    };
    let result = converge(
        &source(false),
        &source(true),
        &[change(
            "feature",
            &json!({}),
            &json!({"dependencies":{"sdk":"1.0.0"}}),
        )],
        Default::default(),
    );
    assert!(
        matches!(result, Err(LockfileError::Conflicts(conflicts)) if conflicts.iter().any(|c|
        c.kind == ConflictKind::SharedDependency && c.path == ["snapshots", "sdk@1.0.0"]))
    );
}

#[test]
fn a_required_cycle_can_forward_the_peer_but_an_optional_sibling_path_cannot_attest_to_it() {
    let source = |added, optional| {
        let graph = workspace(added, false, true);
        let mut doc = graph.project().unwrap().clone();
        let bridge = "bridge@1.0.0";
        doc["packages"]["relay@1.0.0"] = doc["packages"][bridge].clone();
        doc["snapshots"]["relay@1.0.0"] =
            json!({"dependencies":{"bridge":"1.0.0"},"transitivePeerDependencies":["color"]});
        doc["snapshots"][bridge]["dependencies"]["relay"] = "1.0.0".into();
        if optional {
            doc["snapshots"][bridge]["dependencies"]
                .as_object_mut()
                .unwrap()
                .remove("probe");
            doc["snapshots"][bridge]["optionalDependencies"] = json!({"probe":"1.0.0"});
            if !added {
                doc["snapshots"]["probe@1.0.0"]["optional"] = true.into();
            }
        }
        parse(doc)
    };
    let before = json!({});
    let after = json!({"dependencies":{"sdk":"1.0.0"}});
    let changes = [change("feature", &before, &after)];
    for optional in [false, true] {
        let base = source(false, optional);
        let result = converge(&base, &source(true, optional), &changes, Default::default());
        if optional {
            assert!(
                matches!(result,Err(LockfileError::Conflicts(conflicts)) if conflicts.iter().any(|c| c.path==["snapshots","sdk@1.0.0"]))
            );
        } else {
            assert_eq!(
                result.unwrap().project().unwrap()["snapshots"],
                base.project().unwrap()["snapshots"]
            );
        }
    }
}

#[test]
fn a_new_peers_linked_consumer_requires_its_own_binding_evidence() {
    let mut base = workspace(false, false, true).project().unwrap().clone();
    let mut donor = workspace(true, false, true).project().unwrap().clone();
    base["importers"]["packages/probe"] = json!({});
    donor["importers"]["packages/probe"] = json!({});
    donor["snapshots"]["logger@1.1.0"]["dependencies"]["probe"] = "link:packages/probe".into();
    let result = converge(
        &parse(base),
        &parse(donor),
        &[change(
            "feature",
            &json!({}),
            &json!({"dependencies":{"sdk":"1.0.0"}}),
        )],
        Default::default(),
    );
    assert!(
        matches!(result,Err(LockfileError::Conflicts(conflicts)) if conflicts.iter().any(|c| c.path==["snapshots","sdk@1.0.0"]))
    );
}

fn logger_graph(added: bool, painter: &str) -> locksmith::Lockfile {
    let graph = workspace(added, false, true);
    let mut doc = graph.project().unwrap().clone();
    let resolution = doc["packages"]["sdk@1.0.0"]["resolution"].clone();
    let logger = if added {
        "logger@1.1.0"
    } else {
        "logger@1.0.0"
    };
    let debug = format!("4.0.0(painter@{painter})");
    doc["snapshots"]["sdk@1.0.0"]["transitivePeerDependencies"] = json!(["color", "debug"]);
    doc["snapshots"][logger]["transitivePeerDependencies"] = if added {
        json!(["color", "debug"])
    } else {
        json!(["debug"])
    };
    doc["snapshots"][logger]["dependencies"]["tracer"] = "1.0.0(debug@4.0.0)".into();
    doc["packages"]["tracer@1.0.0"] = json!({"resolution":resolution,"peerDependencies":{"debug":"^4"},"peerDependenciesMeta":{"debug":{"optional":true}}});
    doc["snapshots"]["tracer@1.0.0(debug@4.0.0)"] = json!({"optionalDependencies":{"debug":debug}});
    doc["packages"]["debug@4.0.0"] =
        json!({"resolution":resolution,"peerDependencies":{"painter":"*"}});
    doc["snapshots"][format!("debug@{debug}")] =
        json!({"dependencies":{"painter":painter},"optional":true});
    doc["packages"][format!("painter@{painter}")] = json!({"resolution":resolution});
    doc["snapshots"][format!("painter@{painter}")] = json!({"optional":true});
    parse(doc)
}

#[test]
fn a_new_unbound_transitive_peer_preserves_each_existing_consumers_concrete_provider() {
    let source = logger_graph;
    let baseline = source(false, "1.0.0");
    let before = json!({});
    let after = json!({"dependencies":{"sdk":"1.0.0"}});
    let changes = [change("feature", &before, &after)];
    for painter in ["1.0.0", "2.0.0"] {
        let installed = source(true, painter);
        let result = converge(&baseline, &installed, &changes, Default::default());
        if painter == "2.0.0" {
            assert!(
                matches!(result,Err(LockfileError::Conflicts(conflicts)) if conflicts.iter().any(|c| c.kind==ConflictKind::SharedDependency && c.path==["snapshots","sdk@1.0.0"]))
            );
        } else {
            let output = result.unwrap();
            assert_eq!(
                output.project().unwrap()["snapshots"],
                baseline.project().unwrap()["snapshots"]
            );
            assert!(
                converge(&baseline, &output, &changes, Default::default())
                    .unwrap()
                    .documents_equal(&output)
            );
        }
    }
}

#[test]
fn a_stable_sibling_repeats_the_peer_only_when_the_terminal_provider_agrees() {
    let source = |added: bool, explicit: bool, selected: Option<&str>| {
        let graph = workspace(added, false, true);
        let mut doc = graph.project().unwrap().clone();
        // A bare bridge key may hide the concrete provider of its probe.
        let bridge = if explicit {
            "1.0.0(color@1.0.0)"
        } else {
            "1.0.0"
        };
        let probe = |color: &str| format!("1.0.0(color@{color})");
        doc["snapshots"]
            .as_object_mut()
            .unwrap()
            .remove("bridge@1.0.0");
        doc["snapshots"]["sdk@1.0.0"]["dependencies"]["bridge"] = bridge.into();
        doc["snapshots"][format!("bridge@{bridge}")] =
            json!({"dependencies":{"probe":probe("1.0.0")},"transitivePeerDependencies":["color"]});
        if !added || selected.is_some() {
            doc["snapshots"]
                .as_object_mut()
                .unwrap()
                .remove("probe@1.0.0");
        }
        if added && let Some(color) = selected {
            doc["snapshots"]["logger@1.1.0"]["dependencies"]["probe"] = probe(color).into();
        }
        for color in [Some("1.0.0"), if added { selected } else { None }]
            .into_iter()
            .flatten()
        {
            doc["snapshots"][format!("probe@{}", probe(color))] =
                json!({"dependencies":{"color":color}});
            doc["packages"][format!("color@{color}")] = doc["packages"]["bridge@1.0.0"].clone();
            doc["snapshots"][format!("color@{color}")] = json!({});
        }
        parse(doc)
    };
    let before = json!({});
    let after = json!({"dependencies":{"sdk":"1.0.0"}});
    let changes = [change("feature", &before, &after)];
    for (explicit, selected, retain) in [
        (true, None, false),
        (false, None, false),
        (false, Some("2.0.0"), false),
        (false, Some("1.0.0"), true),
    ] {
        let base = source(false, explicit, selected);
        let result = converge(
            &base,
            &source(true, explicit, selected),
            &changes,
            Default::default(),
        );
        if retain {
            let output = result.unwrap();
            assert_eq!(
                output.project().unwrap()["snapshots"],
                base.project().unwrap()["snapshots"]
            );
            assert!(
                converge(&base, &output, &changes, Default::default())
                    .unwrap()
                    .documents_equal(&output)
            );
        } else {
            assert!(
                matches!(result, Err(LockfileError::Conflicts(conflicts)) if conflicts.iter().any(|c|
                c.kind == ConflictKind::SharedDependency && c.path == ["snapshots", "sdk@1.0.0"]))
            );
        }
    }
}

#[test]
fn a_flattened_parent_key_cannot_supply_a_child_from_a_different_concrete_peer_scope() {
    let source = |entry: &str, seed: &str, added| {
        let graph = workspace(added, false, true);
        let mut doc = graph.project().unwrap().clone();
        let parent = "1.0.0(host@1.0.0)";
        let host = format!("1.0.0(seed@{seed})");
        let artifact = doc["packages"]["sdk@1.0.0"]["resolution"].clone();
        let mut body = doc["snapshots"]
            .as_object_mut()
            .unwrap()
            .remove("sdk@1.0.0")
            .unwrap();
        body["dependencies"]["host"] = host.clone().into();
        doc["snapshots"][format!("sdk@{parent}")] = body;
        doc["packages"]["sdk@1.0.0"]["peerDependencies"] = json!({"host":"^1"});
        doc["packages"]["host@1.0.0"] =
            json!({"resolution":artifact,"peerDependencies":{"seed":"^1"}});
        doc["snapshots"][format!("host@{host}")] = json!({"dependencies":{"seed":seed}});
        doc["packages"][format!("seed@{seed}")] = json!({"resolution":artifact});
        doc["snapshots"][format!("seed@{seed}")] = json!({});
        doc["packages"][format!("entry@{entry}")] = json!({"resolution":artifact});
        doc["snapshots"][format!("entry@{entry}")] =
            json!({"dependencies":{"sdk":parent,"host":host,"seed":seed}});
        doc["importers"] =
            json!({".":{"dependencies":{"entry":{"specifier":entry,"version":entry}}}});
        parse(doc)
    };
    let old = source("1.0.0", "1.0.0", false);
    let new = source("2.0.0", "1.1.0", true);
    let before = json!({"dependencies":{"entry":"1.0.0"}});
    let after = json!({"dependencies":{"entry":"2.0.0"}});
    let changes = [change(".", &before, &after)];
    let output = converge(&old, &new, &changes, Default::default()).unwrap();
    assert!(output.documents_equal(&new));
}
