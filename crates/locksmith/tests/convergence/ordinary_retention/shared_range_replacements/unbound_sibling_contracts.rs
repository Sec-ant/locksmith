use super::{INTEGRITY, make, parse, reconcile};
use locksmith::{ConvergeOptions, WorkspaceConfig, converge};
use serde_json::{Value, json};

const SHARED: &str = "1.0.0(host@2.0.0)";

fn graph(installed: bool) -> Value {
    if installed {
        make("2.0.0", "1.1.0", "^1 || ^2", Some(false))
    } else {
        make("1.0.0", "1.0.0", "^1", None)
    }
}

#[test]
fn adopting_an_unbound_peer_preserves_non_boolean_snapshot_metadata() {
    let parent = format!("shared@{SHARED}");
    // The public snapshot equivalence contract permits normalization of boolean optional flags.
    for flag in [json!(false), json!("bogus")] {
        let source = |installed| {
            let mut doc = graph(installed);
            doc["snapshots"][&parent]["optional"] = flag.clone();
            parse(doc)
        };
        let base = source(false);
        let checked = source(true);
        let output = reconcile(&base, &checked).unwrap();
        assert!(locksmith::same_snapshot(
            &output.project().unwrap()["snapshots"][&parent],
            &checked.project().unwrap()["snapshots"][&parent],
        ));
    }
}

#[test]
fn exposing_an_unbound_optional_peer_keeps_the_parents_patch() {
    let source = |entry: &str, installed| {
        let mut doc = graph(installed);
        let patched = "1.0.0(patch_hash=abc)(host@2.0.0)";
        let snapshots = doc["snapshots"].as_object_mut().unwrap();
        let shared = snapshots.remove(&format!("shared@{SHARED}")).unwrap();
        snapshots.insert(format!("shared@{patched}"), shared);
        for owner in [format!("entry@{entry}"), "bridge@1.0.0".into()] {
            doc["snapshots"][owner]["dependencies"]["shared"] = patched.into();
        }
        doc["patchedDependencies"] =
            json!({"shared@1.0.0":{"path":"patches/shared.patch","hash":"abc"}});
        parse(doc)
    };
    let config = WorkspaceConfig::from_pnpm(
        &json!({"patchedDependencies":{"shared@1.0.0":"patches/shared.patch"}}),
    )
    .unwrap();
    let manifest = |entry| json!({"dependencies":{"bridge":"1.0.0","entry":entry,"host":"2.0.0"}});
    let (before, after) = (manifest("1.0.0"), manifest("2.0.0"));
    let base = source("1.0.0", false);
    let installed = source("2.0.0", true);
    let result = converge(
        &base,
        &installed,
        &[super::change(".", &before, &after)],
        ConvergeOptions {
            configuration: Some(&config),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(result.documents_equal(&installed));
}

#[test]
fn v13_preserves_the_selected_host_while_propagating_a_different_unbound_peer() {
    let source = |entry: &str, checker: &str, range: &str, exposes_peer| {
        let mut doc = json!({
            "lockfileVersion":"13.0","settings":{"autoInstallPeers":true,"excludeLinksFromLockfile":false},
            "projects":{".":{"dependencies":{"entry":entry,"bridge":"1.0.0","host":"2.0.0"}}},
            "packages":{
                "bridge@1.0.0":{"integrity":INTEGRITY,"dependencies":{"shared":"1.0.0","host":"2.0.0"}},
                format!("entry@{entry}"):{"integrity":INTEGRITY,"dependencies":{"shared":"1.0.0","host":"2.0.0"}},
                "shared@1.0.0":{"integrity":INTEGRITY,"dependencies":{"checker":checker},
                    "peerDependencies":{"host":{"version":"2.0.0","below":true}}},
                format!("checker@{checker}"):{"integrity":INTEGRITY,
                    "peerDependencies":{"host":{"version":"2.0.0","specifier":range,"optional":true}}},
                "host@2.0.0":{"integrity":INTEGRITY}
            }
        });
        if exposes_peer {
            doc["packages"][format!("checker@{checker}")]["peerDependencies"]["feature"] =
                json!({"specifier":"^1","optional":true});
            for package in ["bridge@1.0.0", "shared@1.0.0"] {
                doc["packages"][package]["unboundPeerDependencies"] = json!(["feature"]);
            }
        }
        parse(doc)
    };
    let base = source("1.0.0", "1.0.0", "^1", false);
    let installed = source("2.0.0", "1.1.0", "^1 || ^2", true);
    let result = reconcile(&base, &installed).unwrap();
    assert!(result.documents_equal(&installed));
    assert!(reconcile(&base, &result).unwrap().documents_equal(&result));
}

#[derive(Clone, Copy, PartialEq)]
enum Branch {
    Agrees,
    DifferentChild,
    DifferentPropagation,
    SuppliesFeature,
}

#[test]
fn a_retained_branch_inherits_an_unbound_name_only_from_matching_installed_paths() {
    let branch = |mode: &str| format!("1.0.0(mode@{mode})");
    let source = |installed, shape| {
        let mut doc = graph(installed);
        let chosen = if installed { "2.0.0" } else { "1.0.0" };
        let package = json!({"resolution":{"integrity":INTEGRITY}});
        doc["packages"]["branch@1.0.0"] =
            json!({"resolution":{"integrity":INTEGRITY},"peerDependencies":{"mode":"*"}});
        for mode in [chosen, "3.0.0"] {
            let other = mode == "3.0.0";
            doc["packages"][format!("mode@{mode}")] = package.clone();
            doc["snapshots"][format!("mode@{mode}")] = json!({});
            let mut body = json!({"dependencies":{"mode":mode,"shared":SHARED,"audit":format!("shared@{SHARED}")}});
            if installed && (!other || shape != Branch::DifferentPropagation) {
                body["transitivePeerDependencies"] = json!(["feature"]);
            }
            if other && shape == Branch::DifferentChild {
                doc["packages"]["shared@1.1.0"] = package.clone();
                doc["snapshots"]["shared@1.1.0"] = json!({});
                body["dependencies"]["shared"] = "1.1.0".into();
                body.as_object_mut()
                    .unwrap()
                    .remove("transitivePeerDependencies");
            }
            if !installed && !other && shape == Branch::SuppliesFeature {
                body["dependencies"]["feature"] = "1.0.0".into();
                doc["packages"]["feature@1.0.0"] = package.clone();
                doc["snapshots"]["feature@1.0.0"] = json!({});
            }
            doc["snapshots"][format!("branch@{}", branch(mode))] = body;
        }
        doc["snapshots"]["bridge@1.0.0"]["dependencies"] =
            json!({"mode":chosen,"branch":branch(chosen)});
        doc["importers"]["other"] = json!({"dependencies":{
            "branch":{"specifier":"1.0.0","version":branch("3.0.0")},
            "mode":{"specifier":"3.0.0","version":"3.0.0"}
        }});
        parse(doc)
    };
    for (shape, expected_mode) in [
        (Branch::Agrees, "1.0.0"),
        (Branch::DifferentChild, "1.0.0"),
        (Branch::DifferentPropagation, "2.0.0"),
        (Branch::SuppliesFeature, "2.0.0"),
    ] {
        let base = source(false, shape);
        let installed = source(true, shape);
        let result = reconcile(&base, &installed).unwrap();
        let snapshots = &result.project().unwrap()["snapshots"];
        let expected = branch(expected_mode);
        assert_eq!(
            snapshots["bridge@1.0.0"]["dependencies"]["branch"],
            expected
        );
        assert_eq!(
            snapshots[format!("branch@{expected}")]["transitivePeerDependencies"],
            json!(["feature"])
        );
    }
}

#[test]
fn an_unreachable_checker_cannot_propagate_its_new_optional_peer() {
    let source = |installed| {
        let mut doc = graph(installed);
        let version = if installed { "2.0.0" } else { "1.0.0" };
        let extension = if installed { "1.1.0" } else { "1.0.0" };
        let package = json!({"resolution":{"integrity":INTEGRITY}});
        let checker = format!("checker@{SHARED}");
        doc["packages"]["checker@1.0.0"] = json!({"resolution":{"integrity":INTEGRITY},
            "peerDependencies":{"host":"^1"},"peerDependenciesMeta":{"host":{"optional":true}}});
        doc["snapshots"][&checker] =
            json!({"dependencies":{"host":"2.0.0","extension":format!("{extension}(host@2.0.0)")}});
        let plugin = &mut doc["packages"][format!("extension@{extension}")];
        *plugin = json!({"resolution":{"integrity":INTEGRITY},
            "peerDependencies":{"host":if installed {"^1 || ^2"} else {"^1"}},
            "peerDependenciesMeta":{"host":{"optional":true}}});
        if installed {
            plugin["peerDependencies"]["retired"] = "^1".into();
            plugin["peerDependenciesMeta"]["retired"] = json!({"optional":true});
            doc["snapshots"][&checker]["transitivePeerDependencies"] = json!(["retired"]);
        }
        doc["snapshots"][format!("extension@{extension}(host@2.0.0)")] =
            json!({"dependencies":{"host":"2.0.0"}});

        // The retained keeper and the updated shared parent choose different checker instances.
        let branch = format!("1.0.0(mode@{version})");
        doc["packages"]["keeper@1.0.0"] = package.clone();
        doc["snapshots"]["keeper@1.0.0"] = json!({"dependencies":{"branch":branch}});
        doc["packages"]["branch@1.0.0"] =
            json!({"resolution":{"integrity":INTEGRITY},"peerDependencies":{"mode":"*"}});
        doc["snapshots"][format!("branch@{branch}")] = json!({"dependencies":{
            "mode":version,"host":version,"checker":format!("1.0.0(host@{version})")
        }});
        if !installed {
            doc["packages"]["host@1.0.0"] = package.clone();
            doc["snapshots"]["host@1.0.0"] = json!({});
            doc["snapshots"]["extension@1.0.0(host@1.0.0)"] =
                json!({"dependencies":{"host":"1.0.0"}});
            doc["snapshots"]["checker@1.0.0(host@1.0.0)"] =
                json!({"dependencies":{"host":"1.0.0","extension":"1.0.0(host@1.0.0)"}});
        }
        doc["packages"][format!("mode@{version}")] = package;
        doc["snapshots"][format!("mode@{version}")] = json!({});
        for owner in [format!("entry@{version}"), "bridge@1.0.0".into()] {
            doc["snapshots"][owner]["dependencies"]["keeper"] = "1.0.0".into();
        }
        parse(doc)
    };
    let result = reconcile(&source(false), &source(true)).unwrap();
    let snapshots = &result.project().unwrap()["snapshots"];
    assert_eq!(
        snapshots["keeper@1.0.0"]["dependencies"]["branch"],
        "1.0.0(mode@1.0.0)"
    );
    assert_eq!(
        snapshots[format!("shared@{SHARED}")]["dependencies"]["checker"],
        "1.1.0(host@2.0.0)"
    );
    assert!(snapshots.get(format!("checker@{SHARED}")).is_none());
    for body in snapshots.as_object().unwrap().values() {
        assert!(
            body["transitivePeerDependencies"]
                .as_array()
                .is_none_or(|names| !names.iter().any(|n| n == "retired"))
        );
    }
}
