use super::{BTreeMap, json, parse, required_protocol_workspace};
use locksmith::{Lockfile, MergeContext, MergeTarget, WorkspaceConfig};
use serde_json::Value;

const READER: &str = "reader@1.0.0(host@1.0.0)";
const SUITE: &str = "suite@2.0.0";
const HOST: &str = "host@1.0.0(engine@2.0.0)(protocol@2.0.0)";

fn source(suite: &str) -> Value {
    let (lock, _) = required_protocol_workspace(suite);
    let mut doc = lock.project().unwrap().clone();
    doc["packages"]["host@1.0.0"]["peerDependencies"]["engine"] = "2.0.0".into();
    doc
}

fn add_other_records(base: &mut Value, installed: &Value) {
    for section in ["packages", "snapshots"] {
        for (key, value) in installed[section].as_object().unwrap() {
            base[section]
                .as_object_mut()
                .unwrap()
                .entry(key.clone())
                .or_insert_with(|| value.clone());
        }
    }
}

fn resolve(base: Value, installed: Value, mixed: Value, backup: Option<Value>) -> Lockfile {
    let mut manifests = BTreeMap::from([
        (
            ".".into(),
            json!({"dependencies":{"suite":"2.0.0","engine":"3.0.0"}}),
        ),
        (
            "other".into(),
            json!({"dependencies":{"host":"1.0.0","engine":"1.0.0"}}),
        ),
    ]);
    if let Some(backup) = backup {
        manifests.insert("backup".into(), backup);
    }
    let config = WorkspaceConfig::from_pnpm(&json!({"dedupePeers":true})).unwrap();
    let context = MergeContext {
        target: MergeTarget::Ours,
        configuration: &config,
        configurations: [&config; 3],
        manifests: &manifests,
        patches: &BTreeMap::new(),
        registry: None,
    };
    let (base, installed, mixed) = (parse(base), parse(installed), parse(mixed));
    context
        .resolve_candidate(&mixed, [&base, &base, &installed], |_| Ok(None))
        .unwrap()
        .expect("whole input records")
        .into_owned()
}

#[test]
fn the_installed_assignment_requires_both_its_ordinary_supplier_and_concrete_host_record() {
    for changed in [SUITE, HOST] {
        let mut base = source("1.0.0");
        let installed = source("2.0.0");
        add_other_records(&mut base, &installed);
        base["packages"]["extra@1.0.0"] = base["packages"]["engine@1.0.0"].clone();
        base["snapshots"]["extra@1.0.0"] = json!({});
        base["snapshots"][changed]["dependencies"]["extra"] = "1.0.0".into();
        let mut mixed = installed.clone();
        for key in [changed, READER, "extra@1.0.0"] {
            mixed["snapshots"][key] = base["snapshots"][key].clone();
        }
        mixed["packages"]["extra@1.0.0"] = base["packages"]["extra@1.0.0"].clone();
        let expected = mixed["snapshots"][READER].clone();
        let out = resolve(base, installed, mixed, None);
        assert_eq!(out.project().unwrap()["snapshots"][READER], expected);
    }
}

#[test]
fn an_exclusive_root_does_not_witness_a_consumer_through_a_different_dependency_alias() {
    let mut base = source("1.0.0");
    let mut installed = source("2.0.0");
    installed["packages"]["hub@2.0.0"] = installed["packages"][SUITE].clone();
    installed["snapshots"]["hub@2.0.0"] = installed["snapshots"][SUITE].clone();
    installed["snapshots"][SUITE] = json!({"dependencies":{"hub":"2.0.0"}});
    add_other_records(&mut base, &installed);
    base["snapshots"][SUITE] = json!({"dependencies":{"redirect":"hub@2.0.0"}});
    let mut mixed = installed.clone();
    for key in [SUITE, READER] {
        mixed["snapshots"][key] = base["snapshots"][key].clone();
    }
    let expected = mixed["snapshots"][READER].clone();
    let out = resolve(base, installed, mixed, None);
    let records = &out.project().unwrap()["snapshots"];
    assert_eq!(records[SUITE]["dependencies"]["redirect"], "hub@2.0.0");
    assert_eq!(records[READER], expected);
}

#[test]
fn an_adopted_supplier_updates_only_the_reader_exclusively_reached_through_it() {
    let observer = "observer@1.0.0(host@1.0.0)";
    let layout = |version| {
        let mut doc = source(version);
        let host = doc["snapshots"][READER]["dependencies"]["host"].clone();
        doc["packages"]["observer@1.0.0"] = doc["packages"]["reader@1.0.0"].clone();
        doc["snapshots"][observer] = doc["snapshots"][READER].clone();
        doc["snapshots"][format!("suite@{version}")]["dependencies"]["observer"] =
            "1.0.0(host@1.0.0)".into();
        doc["packages"]["independent@1.0.0"] = doc["packages"]["engine@1.0.0"].clone();
        doc["snapshots"]["independent@1.0.0"] =
            json!({"dependencies":{"observer":"1.0.0(host@1.0.0)","host":host}});
        doc["importers"]["backup"] =
            json!({"dependencies":{"independent":{"specifier":"1","version":"1.0.0"}}});
        doc
    };
    let base = layout("1.0.0");
    let installed = layout("2.0.0");
    let mut mixed = installed.clone();
    for key in [READER, observer] {
        mixed["snapshots"][key] = base["snapshots"][key].clone();
    }
    let expected = [
        installed["snapshots"][READER].clone(),
        base["snapshots"][observer].clone(),
    ];
    let output = resolve(
        base,
        installed,
        mixed,
        Some(json!({"dependencies":{"independent":"1"}})),
    );
    let snapshots = &output.project().unwrap()["snapshots"];
    assert_eq!(snapshots[READER], expected[0]);
    assert_eq!(snapshots[observer], expected[1]);
}
