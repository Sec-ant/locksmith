use super::{documents, parse, run, with_plugins};
use serde_json::{Value, json};

const SCOPED: &str = "1.0.0(theme@1.0.0)";
const CONFIG: &str = "config@1.0.0(theme@1.0.0)";
const RUNNER: &str = "runner@1.0.0(theme@1.0.0)";

fn keeps_installed_plugin(edit: impl Fn(&mut Value, bool), expected: &str) {
    let [base, native] = documents("16 || 18 || 20");
    let make = |source, scoped| {
        let lock = with_plugins(source, scoped, true, false);
        let mut doc = lock.project().unwrap().clone();
        edit(&mut doc, scoped);
        parse(doc)
    };
    let base = make(&base, false);
    let native = make(&native, true);
    let result = run([&base, &native], ">=18.18.0").unwrap();
    assert_eq!(
        result.project().unwrap()["snapshots"][CONFIG]["dependencies"]["plugin"],
        expected
    );
}

#[test]
fn a_linked_plugin_or_linked_descendant_cannot_witness_an_immutable_cycle() {
    keeps_installed_plugin(
        |doc, scoped| {
            if !scoped {
                doc["snapshots"][CONFIG]["dependencies"]["plugin"] = "link:packages/plugin".into();
            }
            doc["importers"]["packages/plugin"] = json!({});
        },
        SCOPED,
    );
    keeps_installed_plugin(
        |doc, _| {
            doc["importers"]["packages/parser"] = json!({});
            doc["snapshots"][RUNNER]["dependencies"]["parser"] = "link:packages/parser".into();
        },
        SCOPED,
    );
}

#[test]
fn a_direct_peer_or_an_unmatched_transitive_peer_keeps_the_installed_plugin() {
    keeps_installed_plugin(
        |doc, scoped| {
            doc["packages"]["plugin@1.0.0"]["peerDependencies"] = json!({"theme":"1"});
            let key = if scoped {
                "plugin@1.0.0(theme@1.0.0)"
            } else {
                "plugin@1.0.0"
            };
            doc["snapshots"][key]["dependencies"]["theme"] = "1.0.0".into();
        },
        SCOPED,
    );
    keeps_installed_plugin(
        |doc, scoped| {
            if scoped {
                doc["snapshots"]["plugin@1.0.0(theme@1.0.0)"]["transitivePeerDependencies"] =
                    json!(["icons", "theme"]);
                doc["packages"]["runner@1.0.0"]["peerDependencies"]["icons"] = "*".into();
                doc["packages"]["runner@1.0.0"]["peerDependenciesMeta"]["icons"] =
                    json!({"optional":true});
            }
        },
        SCOPED,
    );
}

#[test]
fn an_opaque_installed_suffix_does_not_establish_the_same_inherited_bindings() {
    const HASHED: &str = "1.0.0(8f3a1932ef46e7fad535b65c793c6cc0)";
    keeps_installed_plugin(
        |doc, scoped| {
            if scoped {
                let records = doc["snapshots"].as_object_mut().unwrap();
                let plugin = records.remove("plugin@1.0.0(theme@1.0.0)").unwrap();
                records.insert(format!("plugin@{HASHED}"), plugin);
                doc["snapshots"][CONFIG]["dependencies"]["plugin"] = HASHED.into();
            }
        },
        HASHED,
    );
}

#[test]
fn a_changed_artifact_or_dependency_alias_inside_a_cycle_keeps_its_installed_instance() {
    keeps_installed_plugin(
        |doc, scoped| {
            if scoped {
                doc["packages"]["runner@1.0.0"]["resolution"]["integrity"] =
                    "sha512-repacked".into();
            }
        },
        SCOPED,
    );
    keeps_installed_plugin(
        |doc, scoped| {
            let parser = if scoped {
                "native-parser"
            } else {
                "legacy-parser"
            };
            let key = format!("{parser}@1.0.0");
            doc["packages"][&key] = json!({"resolution":{"integrity":format!("sha512-{parser}")}});
            doc["snapshots"][&key] = json!({});
            doc["snapshots"][RUNNER]["dependencies"]["parser"] = key.into();
        },
        SCOPED,
    );
}
