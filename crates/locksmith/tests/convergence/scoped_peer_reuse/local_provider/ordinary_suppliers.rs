mod hook_witness;

use super::{
    Lockfile, Scope, Value, adopted_workspace, change, complete_parent, converge, json, parse,
    resolve_parent, workspace,
};

const SUITE: &str = "suite@1.0.0";
const READER: &str = "reader@1.0.0(host@1.0.0)";
const OLD_HOST: &str = "1.0.0(engine@1.0.0)(protocol@1.0.0)";

fn merge_records(
    shape: impl Fn(&mut Value, &str),
    retained: &[&str],
) -> (Lockfile, Lockfile, Lockfile) {
    let source = |version| {
        let lock = complete_parent(version, false);
        let mut doc = lock.project().unwrap().clone();
        shape(&mut doc, version);
        parse(doc)
    };
    let good = source("1.0.0");
    let incoming = source("2.0.0");
    let mut mixed = incoming.project().unwrap().clone();
    for &key in retained {
        mixed["snapshots"][key] = good.project().unwrap()["snapshots"][key].clone();
    }
    let resolved = resolve_parent(&good, &incoming, &parse(mixed));
    (good, incoming, resolved)
}

#[test]
fn forwarding_cycles_and_shared_consumers_restore_all_ordinary_suppliers_together() {
    let wrapper = "1.0.0(host@1.0.0)";
    let (good, _, resolved) = merge_records(
        |doc, _| {
            let publication = doc["packages"]["engine@1.0.0"].clone();
            let installed = doc["snapshots"][READER]["dependencies"]["host"].clone();
            doc["packages"]["wrapper@1.0.0"] = publication.clone();
            doc["snapshots"][format!("wrapper@{wrapper}")] = json!({
                "dependencies":{"reader":wrapper,"again":format!("wrapper@{wrapper}")},
                "transitivePeerDependencies":["host"]
            });
            doc["snapshots"][SUITE]["dependencies"]["wrapper"] = wrapper.into();
            doc["packages"]["private@1.0.0"] = publication;
            doc["snapshots"]["private@1.0.0"] =
                json!({"dependencies":{"reader":wrapper,"host":installed}});
            doc["snapshots"][SUITE]["dependencies"]["private"] = "1.0.0".into();
        },
        &[READER],
    );
    let doc = resolved.project().unwrap();
    for key in [SUITE, "private@1.0.0", READER] {
        assert_eq!(
            doc["snapshots"][key],
            good.project().unwrap()["snapshots"][key]
        );
        assert_eq!(doc["snapshots"][key]["dependencies"]["host"], OLD_HOST);
    }
}

#[test]
fn a_witness_for_one_reader_cannot_replace_an_independent_peers_host_or_another_artifact() {
    let witness = "witness@1.0.0(host@1.0.0)";
    let (good, incoming, resolved) = merge_records(
        |doc, version| {
            doc["packages"]["witness@1.0.0"] = doc["packages"]["reader@1.0.0"].clone();
            doc["packages"]["witness@1.0.0"]["resolution"]["integrity"] =
                format!("sha512-witness-{version}").into();
            doc["snapshots"][witness] = doc["snapshots"][READER].clone();
            doc["snapshots"][SUITE]["dependencies"]["witness"] = "1.0.0(host@1.0.0)".into();
            doc["packages"]["side@1.0.0"] = doc["packages"]["engine@1.0.0"].clone();
            doc["snapshots"]["side@1.0.0"] = json!({"dependencies":{
                "witness":"1.0.0(host@1.0.0)", "host":doc["snapshots"][READER]["dependencies"]["host"]
            }});
            doc["snapshots"][SUITE]["dependencies"]["side"] = "1.0.0".into();
        },
        &[READER, witness],
    );
    let records = &resolved.project().unwrap()["snapshots"];
    assert_eq!(
        records[SUITE],
        incoming.project().unwrap()["snapshots"][SUITE]
    );
    assert_eq!(
        records[READER],
        good.project().unwrap()["snapshots"][READER]
    );
}

#[test]
fn restoring_the_supplier_requires_the_same_parent_and_complete_provider_subtree() {
    let different_parent = merge_records(
        |doc, version| {
            doc["packages"][SUITE]["resolution"]["integrity"] =
                format!("sha512-suite-{version}").into();
        },
        &[READER],
    );
    let different_subtree = merge_records(
        |doc, version| {
            let tool = format!("tool@{version}");
            doc["packages"][&tool] = doc["packages"]["engine@1.0.0"].clone();
            doc["snapshots"][&tool] = json!({});
            doc["snapshots"][format!("host@{OLD_HOST}")]["dependencies"]["tool"] = version.into();
        },
        &[READER],
    );
    let linked_child = merge_records(
        |doc, _| {
            doc["snapshots"][SUITE]["dependencies"]["local"] = "link:shared".into();
        },
        &[READER],
    );
    let peer_owner = merge_records(
        |doc, _| {
            doc["packages"]["forwarder@1.0.0"] = doc["packages"]["reader@1.0.0"].clone();
            doc["snapshots"]["forwarder@1.0.0(host@1.0.0)"] = json!({"dependencies":{
                "reader":"1.0.0(host@1.0.0)", "host":doc["snapshots"][READER]["dependencies"]["host"]
            }});
            doc["snapshots"][SUITE]["dependencies"]["forwarder"] = "1.0.0(host@1.0.0)".into();
        },
        &[READER],
    );
    for (good, installed, resolved) in [
        different_parent,
        different_subtree,
        linked_child,
        peer_owner,
    ] {
        let snapshots = &resolved.project().unwrap()["snapshots"];
        assert_eq!(
            snapshots[SUITE],
            installed.project().unwrap()["snapshots"][SUITE]
        );
        assert_eq!(
            snapshots[READER],
            good.project().unwrap()["snapshots"][READER]
        );
    }
}

#[test]
fn an_adopted_forwarding_cycle_respects_the_nearest_ordinary_supply() {
    let source = |version: &str, independent: bool| {
        let (lock, manifest) = adopted_workspace(version);
        let mut doc = lock.project().unwrap().clone();
        let wrapper = format!("{version}(host@1.0.0)");
        doc["packages"][format!("wrapper@{version}")] = doc["packages"]["engine@1.0.0"].clone();
        doc["snapshots"][format!("wrapper@{wrapper}")] = json!({
            "transitivePeerDependencies":["host"],
            "dependencies":{"reader":"1.0.0(host@1.0.0)","wrapper":wrapper}
        });
        let deps = doc["snapshots"][format!("suite@{version}")]["dependencies"]
            .as_object_mut()
            .unwrap();
        deps.remove("reader");
        deps.insert("wrapper".into(), wrapper.into());
        if independent {
            deps.insert("host".into(), "1.0.0(engine@1.0.0)".into());
        }
        (parse(doc), manifest)
    };
    for independent in [false, true] {
        let (base, old) = source("1.0.0", independent);
        let (candidate, new) = source("2.0.0", independent);
        let output = converge(
            &base,
            &candidate,
            &[change(".", &old, &new)],
            Default::default(),
        )
        .unwrap();
        let snapshots = &output.project().unwrap()["snapshots"];
        assert_eq!(
            snapshots[READER]["dependencies"]["host"],
            snapshots["suite@2.0.0"]["dependencies"]["host"]
        );
    }
}

#[test]
fn an_unrelated_importer_addition_keeps_the_retained_reader_if_its_installed_target_is_missing() {
    let (base, before) = workspace("1.0.0", true, Scope::Parent);
    let mut doc = base.project().unwrap().clone();
    let mut after = before.clone();
    after["dependencies"]["added"] = "1".into();
    doc["importers"]["."]["dependencies"]["added"] = json!({"specifier":"1","version":"1.0.0"});
    doc["packages"]["added@1.0.0"] = doc["packages"]["engine@1.0.0"].clone();
    doc["snapshots"]["added@1.0.0"] = json!({});
    doc["snapshots"][READER]["dependencies"]["host"] = "1.0.0(engine@9.0.0)".into();
    let candidate = parse(doc);
    let changes = [change(".", &before, &after)];
    let output = converge(&base, &candidate, &changes, Default::default()).unwrap();
    output.validate(Default::default()).unwrap();
    let graph = output.project().unwrap();
    assert_eq!(
        graph["importers"]["."]["dependencies"]["added"]["version"],
        "1.0.0"
    );
    assert_eq!(
        graph["snapshots"][READER],
        base.project().unwrap()["snapshots"][READER]
    );
    let config = locksmith::WorkspaceConfig::from_pnpm(&json!({"dedupePeers":true})).unwrap();
    assert!(matches!(
        locksmith::converge_in_with_read_package(
            locksmith::FileRoots {
                lockfile_dir: std::path::Path::new(env!("CARGO_MANIFEST_DIR")),
                home_dir: None,
            },
            &base,
            &candidate,
            &changes,
            locksmith::ConvergeOptions {
                no_orphans: true,
                configuration: Some(&config),
                ..Default::default()
            }
        ),
        Err(locksmith::LockfileError::InvalidGraph(_))
    ));
}

#[test]
fn a_mixed_parent_path_cannot_supply_a_third_host_that_neither_reader_used() {
    let third = "1.0.0(engine@3.0.0)(protocol@1.0.0)";
    let holder = "holder@1.0.0";
    let backup = "backup@1.0.0";
    let (good, _, result) = merge_records(
        |doc, version| {
            let publication = doc["packages"]["engine@1.0.0"].clone();
            doc["packages"][holder] = publication.clone();
            doc["packages"][backup] = publication;
            doc["snapshots"][format!("host@{third}")] =
                json!({"dependencies":{"engine":"3.0.0","protocol":"1.0.0"}});
            let suite = doc["snapshots"][SUITE]["dependencies"]
                .as_object_mut()
                .unwrap();
            suite.remove("reader");
            suite.insert("holder".into(), "1.0.0".into());
            suite.insert("backup".into(), "1.0.0".into());
            if version == "1.0.0" {
                doc["snapshots"][holder] = json!({
                    "dependencies":{"reader":"1.0.0(host@1.0.0)"}, "transitivePeerDependencies":["host"]
                });
                doc["snapshots"][backup] = json!({});
            } else {
                suite.insert("host".into(), third.into());
                doc["snapshots"][holder] = json!({});
                doc["snapshots"][backup] = json!({"dependencies":{
                    "reader":"1.0.0(host@1.0.0)", "host":doc["snapshots"][READER]["dependencies"]["host"]
                }});
            }
        },
        &[holder, backup, READER],
    );
    let records = &result.project().unwrap()["snapshots"];
    assert_eq!(records[SUITE]["dependencies"]["host"], third);
    assert_eq!(
        records[READER],
        good.project().unwrap()["snapshots"][READER]
    );
}
