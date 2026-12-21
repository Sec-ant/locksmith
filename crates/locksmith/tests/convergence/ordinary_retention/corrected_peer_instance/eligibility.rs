use super::{INSTALLED, OLD, RENAMED, documents, parse, project};
use locksmith::{ConflictKind, LockfileError};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

fn sources() -> [Value; 2] {
    documents(true, true, true).map(|lock| lock.project().unwrap().clone())
}

fn assert_parent_conflict([base, installed]: [Value; 2]) {
    let base = parse(base);
    let installed = parse(installed);
    base.validate(Default::default()).unwrap();
    installed.validate(Default::default()).unwrap();
    let Err(LockfileError::Conflicts(rows)) = project(&base, &installed, false) else {
        panic!("expected a shared parent conflict");
    };
    assert!(rows.iter().any(|row| {
        row.kind == ConflictKind::SharedDependency && row.path == ["snapshots", "parent@1.0.0"]
    }));
}

#[test]
fn the_named_transport_needs_a_concrete_registry_instance_accepted_by_both_helpers() {
    let old = format!("helper@{OLD}");
    let [mut base, installed] = sources();
    base["snapshots"][&old]["optionalDependencies"]
        .as_object_mut()
        .unwrap()
        .remove("transport");
    assert_parent_conflict([base, installed]);

    let [mut base, installed] = sources();
    base["snapshots"][&old]["optionalDependencies"]["transport"] = "link:transport".into();
    base["importers"]["transport"] = json!({});
    assert_parent_conflict([base, installed]);

    let mut pair = sources();
    for doc in &mut pair {
        for release in ["helper@1.1.0", "helper@1.2.0"] {
            doc["packages"][release]["peerDependencies"]["transport"] = "^2".into();
        }
    }
    assert_parent_conflict(pair);
}

#[test]
fn a_qualified_transport_reference_identifies_the_actual_package() {
    for name in ["transport", "other-transport"] {
        let mut pair = sources();
        let pin = "1.0.0(runtime@1.0.0)";
        for (doc, legacy) in pair.iter_mut().zip([OLD, RENAMED]) {
            if name != "transport" {
                doc["packages"]["other-transport@1.0.0"] =
                    doc["packages"]["transport@1.0.0"].clone();
                doc["snapshots"][format!("other-transport@{pin}")] =
                    doc["snapshots"][format!("transport@{pin}")].clone();
            }
            doc["snapshots"][format!("helper@{legacy}")]["optionalDependencies"]["transport"] =
                format!("{name}@{pin}").into();
        }
        if name != "transport" {
            assert_parent_conflict(pair);
        } else {
            let [base, installed] = pair.map(parse);
            let out = project(&base, &installed, false).unwrap();
            assert_eq!(
                out.project().unwrap()["snapshots"]["nightly@1.0.0"]["dependencies"]["helper"],
                RENAMED
            );
        }
    }
}

#[test]
fn a_broader_platform_alone_does_not_correct_an_already_accurate_peer_name() {
    let mut pair = sources();
    pair[0]["snapshots"][format!("helper@{OLD}")]["optionalDependencies"]["transport"] =
        "1.0.0(runtime@2.0.0)".into();
    for doc in &mut pair {
        doc["packages"]["helper@1.1.0"]["os"] = json!(["linux"]);
    }
    assert_parent_conflict(pair);
}

#[test]
fn a_peer_absent_from_the_identity_must_be_optional_and_unbound() {
    for (optional, bound) in [(true, false), (false, false), (true, true)] {
        let mut pair = sources();
        for (doc, helper) in pair.iter_mut().zip([OLD, INSTALLED]) {
            for release in ["helper@1.1.0", "helper@1.2.0"] {
                doc["packages"][release]["peerDependencies"]["ambient"] = "*".into();
                if optional {
                    doc["packages"][release]["peerDependenciesMeta"]["ambient"] =
                        json!({"optional":true});
                }
            }
            if bound {
                doc["packages"]["ambient@1.0.0"] =
                    json!({"resolution":{"integrity":"sha512-ambient"}});
                doc["snapshots"]["ambient@1.0.0"] = json!({});
                doc["snapshots"][format!("helper@{helper}")]["optionalDependencies"]["ambient"] =
                    "1.0.0".into();
            }
        }
        if optional && !bound {
            let [base, installed] = pair.map(parse);
            let out = project(&base, &installed, false).unwrap();
            assert_eq!(
                out.project().unwrap()["snapshots"]["parent@1.0.0"]["dependencies"]["helper"],
                INSTALLED
            );
        } else {
            assert_parent_conflict(pair);
        }
    }
}

#[test]
fn matching_peer_bindings_do_not_authorize_a_changed_ordinary_descendant() {
    let mut pair = sources();
    for (doc, version) in pair.iter_mut().zip(["1.0.0", "2.0.0"]) {
        doc["snapshots"][format!("helper@{INSTALLED}")]["dependencies"]["formatter"] =
            version.into();
        doc["packages"][format!("formatter@{version}")] =
            json!({"resolution":{"integrity":"sha512-formatter"}});
        doc["snapshots"][format!("formatter@{version}")] = json!({});
    }
    assert_parent_conflict(pair);
}

#[test]
fn a_nested_transport_needs_a_named_peer_and_the_runtime_actually_supplied_by_its_helper() {
    let old = "1.0.0(runtime@1.0.0)";
    let digest = format!("{:x}", Sha256::digest("runtime@1.0.0"));
    for spelling in ["1.0.0".to_owned(), format!("1.0.0({})", &digest[..32])] {
        let [mut base, installed] = sources();
        base["snapshots"][format!("transport@{spelling}")] =
            base["snapshots"][format!("transport@{old}")].clone();
        base["snapshots"][format!("helper@{OLD}")]["optionalDependencies"]["transport"] =
            spelling.into();
        assert_parent_conflict([base, installed]);
    }
    let mut pair = sources();
    for doc in &mut pair {
        let transport = doc["packages"]["transport@1.0.0"].as_object_mut().unwrap();
        transport.remove("peerDependencies");
        transport.remove("peerDependenciesMeta");
    }
    assert_parent_conflict(pair);

    let [mut base, installed] = sources();
    base["snapshots"][format!("helper@{OLD}")]["dependencies"]["runtime"] = "2.0.0".into();
    assert_parent_conflict([base, installed]);
}

#[test]
fn a_helpers_own_platform_limit_cannot_mask_a_new_limit_on_its_nested_runtime() {
    let mut pair = sources();
    for doc in &mut pair {
        for package in ["helper@1.1.0", "helper@1.2.0", "runtime@2.0.0"] {
            doc["packages"][package]["os"] = json!(["linux"]);
        }
    }
    assert_parent_conflict(pair);
}

// A v9 identity occurs in snapshot keys, dependency references, and importer pins.
fn rename_instances(doc: &mut Value, rename: impl Fn(&str) -> String) {
    let snapshots = doc["snapshots"].as_object_mut().unwrap();
    for (key, mut body) in std::mem::take(snapshots) {
        for group in ["dependencies", "optionalDependencies"] {
            if let Some(edges) = body.get_mut(group).and_then(Value::as_object_mut) {
                for reference in edges.values_mut() {
                    *reference = rename(reference.as_str().unwrap()).into();
                }
            }
        }
        snapshots.insert(rename(&key), body);
    }
    for project in doc["importers"].as_object_mut().unwrap().values_mut() {
        if let Some(edges) = project
            .get_mut("dependencies")
            .and_then(Value::as_object_mut)
        {
            for pin in edges.values_mut() {
                pin["version"] = rename(pin["version"].as_str().unwrap()).into();
            }
        }
    }
}

#[test]
fn an_unchanged_peer_of_transport_can_be_supplied_outside_the_helper() {
    let mut pair = sources();
    for doc in &mut pair {
        rename_instances(doc, |pin| {
            pin.replace("1.0.0(runtime@", "1.0.0(locale@1.0.0)(runtime@")
        });
        doc["packages"]["locale@1.0.0"] = json!({"resolution":{"integrity":"sha512-locale"}});
        doc["snapshots"]["locale@1.0.0"] = json!({});
        doc["packages"]["transport@1.0.0"]["peerDependencies"]["locale"] = "*".into();
        for runtime in ["1.0.0", "2.0.0"] {
            let key = format!("transport@1.0.0(locale@1.0.0)(runtime@{runtime})");
            doc["snapshots"][key]["dependencies"]["locale"] = "1.0.0".into();
        }
    }
    let [base, installed] = pair.map(parse);
    let out = project(&base, &installed, false).unwrap();
    let body = &out.project().unwrap()["snapshots"]["parent@1.0.0"]["dependencies"];
    assert_eq!(
        body["helper"],
        installed.project().unwrap()["snapshots"]["parent@1.0.0"]["dependencies"]["helper"]
    );
    assert_eq!(body["side"], "1.0.0");
}

#[test]
fn two_recorded_corrected_identities_with_the_same_bindings_are_ambiguous() {
    let mut pair = sources();
    for doc in &mut pair {
        rename_instances(doc, |pin| {
            pin.replace("1.1.0(transport@", "1.1.0(ambient@1.0.0)(transport@")
                .replace("1.2.0(transport@", "1.2.0(ambient@1.0.0)(transport@")
        });
        for release in ["helper@1.1.0", "helper@1.2.0"] {
            doc["packages"][release]["peerDependencies"]["ambient"] = "*".into();
        }
        doc["packages"]["ambient@1.0.0"] = json!({"resolution":{"integrity":"sha512-ambient"}});
        doc["snapshots"]["ambient@1.0.0"] = json!({});
        for (key, body) in doc["snapshots"].as_object_mut().unwrap() {
            if key.starts_with("helper@") {
                body["dependencies"]["ambient"] = "1.0.0".into();
            }
        }
    }
    let installed = &mut pair[1];
    let first = RENAMED.replace("(transport@", "(ambient@1.0.0)(transport@");
    let second = format!("{RENAMED}(ambient@1.0.0)");
    installed["snapshots"][format!("helper@{second}")] =
        installed["snapshots"][format!("helper@{first}")].clone();
    installed["importers"]["alternative"] =
        json!({"dependencies":{"helper":{"specifier":"1.1.0","version":second}}});
    assert_parent_conflict(pair);
}
