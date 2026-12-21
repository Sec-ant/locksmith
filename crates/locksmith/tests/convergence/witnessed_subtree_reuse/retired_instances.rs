use super::{ADDED, BASE, installed_workspaces, json, lock, manifest, parse, pin};
use crate::change;
use locksmith::{ConvergeOptions, ValidateOptions, WorkspaceConfig, converge};
use serde_json::Value;

const NEW_LEAF: &str = "1.1.0";

// The archive removes widget but retains its host. The feature adds
// collection, which loads the same widget release with an automatic host.
fn graph(added: bool, host: &str, leaf: &str) -> Value {
    let widget = format!("{BASE}(host@{host})");
    let mut roots = json!({".":{},"archive":{"dependencies":{"host":pin(BASE,BASE)}},"feature":{}});
    let mut snapshots = json!({"host@1.0.0":{},
        format!("host@{host}"): {}, format!("leaf@{leaf}"): {},
        format!("widget@{widget}"):{"dependencies":{"host":host,"leaf":leaf}}});
    if added {
        roots["feature"]["dependencies"]["collection"] = pin(BASE, &widget);
        snapshots[format!("collection@{widget}")] = json!({"dependencies":{"widget":widget},
            "transitivePeerDependencies":["host"]});
    } else {
        roots["archive"]["dependencies"]["widget"] = pin(BASE, &widget);
    }
    let mut doc = lock(roots, snapshots).project().unwrap().clone();
    doc["packages"]["widget@1.0.0"]["peerDependencies"] = json!({"host":"*"});
    doc["settings"] =
        json!({"autoInstallPeers":true,"dedupePeers":true,"excludeLinksFromLockfile":false});
    doc
}

#[test]
fn a_removed_widget_snapshot_can_be_recreated_for_a_new_workspace_from_the_same_record() {
    let target = graph(false, BASE, BASE);
    let installed = graph(true, ADDED, BASE);
    let old = "widget@1.0.0(host@1.0.0)";
    assert!(target["snapshots"].get(old).is_some());
    assert!(installed["snapshots"].get(old).is_none());
    let result = installed_workspaces(&target, &installed, &["archive", "feature"]);
    assert_eq!(result.project(), Some(&graph(true, BASE, BASE)));
}

#[test]
fn restoring_a_removed_widget_cannot_restore_the_leaf_replaced_by_the_final_override() {
    let from = graph(false, BASE, BASE);
    let mut to = graph(true, ADDED, NEW_LEAF);
    let overrides = json!({"widget>leaf":NEW_LEAF});
    to["overrides"] = overrides.clone();
    let before = WorkspaceConfig::from_pnpm(&json!({"dedupePeers":true})).unwrap();
    let after =
        WorkspaceConfig::from_pnpm(&json!({"dedupePeers":true,"overrides":overrides})).unwrap();
    let options = ConvergeOptions {
        baseline_configuration: Some(&before),
        configuration: Some(&after),
        no_orphans: true,
        ..Default::default()
    };
    let old = [manifest(&from, "archive"), manifest(&from, "feature")];
    let new = [manifest(&to, "archive"), manifest(&to, "feature")];
    let changes = [
        change("archive", &old[0], &new[0]),
        change("feature", &old[1], &new[1]),
    ];
    let target = parse(from);
    let out = converge(&target, &parse(to), &changes, options).unwrap();
    out.validate(ValidateOptions {
        no_orphans: true,
        ..Default::default()
    })
    .unwrap();
    let doc = out.project().unwrap();
    let collection = doc["importers"]["feature"]["dependencies"]["collection"]["version"]
        .as_str()
        .unwrap();
    let widget = doc["snapshots"][format!("collection@{collection}")]["dependencies"]["widget"]
        .as_str()
        .unwrap();
    assert_eq!(
        doc["snapshots"][format!("widget@{widget}")]["dependencies"]["leaf"],
        NEW_LEAF
    );
    assert_eq!(doc["overrides"], overrides);
    assert!(
        converge(&target, &out, &changes, options)
            .unwrap()
            .documents_equal(&out)
    );
}

#[test]
fn an_ordinary_alias_for_another_host_cannot_authorize_the_archives_host() {
    let target = graph(false, BASE, BASE);
    let mut installed = graph(true, ADDED, BASE);
    let collection = "collection@1.0.0(host@2.0.0)";
    installed["packages"]["host@3.0.0"] = json!({"resolution":{"integrity":"sha512-host3"}});
    installed["snapshots"]["host@3.0.0"] = json!({});
    installed["snapshots"][collection]["dependencies"]["drawing-host"] = "host@3.0.0".into();

    let result = installed_workspaces(&target, &installed, &["archive", "feature"]);
    let doc = result.project().unwrap();
    let pin = doc["importers"]["feature"]["dependencies"]["collection"]["version"]
        .as_str()
        .unwrap();
    let edges = &doc["snapshots"][format!("collection@{pin}")]["dependencies"];
    assert_eq!(edges["drawing-host"], "host@3.0.0");
    let widget = edges["widget"].as_str().unwrap();
    let host = &doc["snapshots"][format!("widget@{widget}")]["dependencies"]["host"];
    // The frozen input loads host@2. Native staged installation can use the
    // local alias at host@3. Neither scope supplies the archive's host@1.
    assert!(host == ADDED || host == "3.0.0");
}
