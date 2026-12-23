use super::super::{change, parse};
use locksmith::{
    ConflictKind, ConvergeOptions, Lockfile, LockfileError, Value, WorkspaceConfig, converge,
};
use serde_json::json;
use std::collections::BTreeMap;

const CONSUMER: &str = "widget@1.0.0(engine@1.0.0)";
const APP: &str = "apps/new";

fn native_locks() -> [Lockfile; 2] {
    [
        include_str!("../../fixtures/file-provider/merge-base.yaml"),
        include_str!("../../fixtures/file-provider/merge-donor.yaml"),
    ]
    .map(|raw| Lockfile::parse(raw).unwrap())
}

fn config() -> WorkspaceConfig {
    let settings =
        json!({"dedupePeers":true,"overrides":{"host@1.0.0>engine":"file:assets/engine.tgz"}});
    WorkspaceConfig::from_pnpm_version(&settings, &"10.33.2".parse().unwrap()).unwrap()
}

fn manifest(lock: &Lockfile, id: &str) -> Value {
    let mut m = json!({});
    for (name, dep) in lock.project().unwrap()["importers"][id]["dependencies"]
        .as_object()
        .into_iter()
        .flatten()
    {
        m["dependencies"][name] = dep["specifier"].clone();
    }
    m
}

fn adopt_plugin(base: &Lockfile, donor: &Lockfile) -> Result<Lockfile, LockfileError> {
    let config = config();
    let (before, after) = (manifest(base, APP), manifest(donor, APP));
    let (old_tools, new_tools) = (manifest(base, "tools"), manifest(donor, "tools"));
    let mut changes = vec![change(APP, &before, &after)];
    if old_tools != new_tools {
        changes.push(change("tools", &old_tools, &new_tools));
    }
    converge(
        base,
        donor,
        &changes,
        ConvergeOptions {
            configuration: Some(&config),
            ..Default::default()
        },
    )
}

#[test]
fn a_new_plugin_and_its_importer_share_the_recorded_registry_artifact() {
    let [base, donor] = native_locks();
    let out = adopt_plugin(&base, &donor).unwrap();
    let doc = out.project().unwrap();
    let deps = &doc["importers"][APP]["dependencies"];
    let snapshots = &doc["snapshots"];
    let pin = |value: &Value| value.as_str().unwrap().to_owned();
    let plugin = &snapshots[format!("plugin@{}", pin(&deps["plugin"]["version"]))];
    let host = &snapshots[format!("host@{}", pin(&plugin["dependencies"]["host"]))];
    let widget = &snapshots[format!("widget@{}", pin(&host["dependencies"]["widget"]))];
    assert_eq!(deps["engine"]["version"], "1.0.0");
    assert_eq!(widget["dependencies"]["engine"], deps["engine"]["version"]);
    assert!(adopt_plugin(&base, &out).unwrap().documents_equal(&out));
}

#[test]
fn an_upgraded_plugin_can_share_the_registry_artifact_through_an_importer_alias() {
    let [base, donor] = native_locks().map(|lock| {
        let mut doc = lock.project().unwrap().clone();
        let deps = doc["importers"][APP]["dependencies"]
            .as_object_mut()
            .unwrap();
        deps.remove("engine");
        deps.insert(
            "runtime".into(),
            json!({"specifier":"npm:engine@1","version":"engine@1.0.0"}),
        );
        parse(doc)
    });
    let mut doc = base.project().unwrap().clone();
    doc["importers"][APP]["dependencies"]["plugin"] =
        json!({"specifier":"0.9.0","version":"0.9.0"});
    doc["packages"]["plugin@0.9.0"] = json!({"resolution":{"integrity":"sha512-old-plugin"}});
    doc["snapshots"]["plugin@0.9.0"] = json!({});
    let result = adopt_plugin(&parse(doc), &donor).unwrap();
    assert_eq!(
        result.project().unwrap()["snapshots"][CONSUMER]["dependencies"]["engine"],
        "1.0.0"
    );
}

#[test]
fn a_registry_supplier_in_another_importer_cannot_authorize_the_change() {
    let make = |lock: Lockfile, installed| {
        let mut doc = lock.project().unwrap().clone();
        let engine = doc["importers"][APP]["dependencies"]
            .as_object_mut()
            .unwrap()
            .remove("engine")
            .unwrap();
        doc["importers"]["tools"] = json!({});
        doc["importers"]["docs"] = json!({});
        if installed {
            doc["importers"]["tools"] = json!({"dependencies":{
                "engine":engine, "observer":{"specifier":"1.0.0","version":"1.0.0"},
                "docs":{"specifier":"workspace:*","version":"link:../docs"}
            }});
            doc["packages"]["observer@1.0.0"] =
                json!({"resolution":{"integrity":"sha512-observer"}});
            doc["packages"]["reporter@1.0.0"] =
                json!({"resolution":{"integrity":"sha512-reporter"}});
            doc["snapshots"]["observer@1.0.0"] =
                json!({"dependencies":{"engine":"1.0.0","reporter":"1.0.0"}});
            doc["snapshots"]["reporter@1.0.0"] = json!({"dependencies":{"engine":"1.0.0"}});
        }
        parse(doc)
    };
    let [base, donor] = native_locks();
    assert!(
        matches!(adopt_plugin(&make(base, false), &make(donor, true)), Err(LockfileError::Conflicts(conflicts))
        if conflicts.iter().any(|c| c.kind == ConflictKind::SharedDependency && c.path == ["snapshots", CONSUMER]))
    );
}

#[test]
fn a_native_file_peer_does_not_authorize_an_independent_package_collision() {
    let [base, donor] = native_locks();
    let mut doc = base.project().unwrap().clone();
    doc["packages"]["engine@1.0.0"]["resolution"]["integrity"] = "sha512-other".into();
    let result = adopt_plugin(&parse(doc), &donor);
    assert!(matches!(result, Err(LockfileError::Conflicts(conflicts))
        if conflicts.iter().any(|c| c.kind == ConflictKind::SharedDependency && c.path == ["packages", "engine@1.0.0"])));
}

#[test]
fn a_shared_file_peer_cannot_explain_an_ordinary_child_upgrading_too() {
    let [base, donor] = native_locks();
    let with_child = |lock: Lockfile, version: &str| {
        let mut doc = lock.project().unwrap().clone();
        let key = format!("helper@{version}");
        doc["packages"][&key] = json!({"resolution":{"integrity":"sha512-helper"}});
        doc["snapshots"][&key] = json!({});
        doc["snapshots"][CONSUMER]["dependencies"]["helper"] = version.into();
        parse(doc)
    };
    let result = adopt_plugin(&with_child(base, "1.0.0"), &with_child(donor, "1.1.0"));
    assert!(matches!(result, Err(LockfileError::Conflicts(conflicts))
        if conflicts.iter().any(|c| c.kind == ConflictKind::SharedDependency && c.path == ["snapshots", CONSUMER])));
}

#[test]
fn recovering_a_file_peer_keeps_the_consumers_other_workspace_link() {
    let [base, donor] = native_locks();
    let with_link = |lock: &Lockfile, path: &str| {
        let mut doc = lock.project().unwrap().clone();
        doc["importers"]["apps/support"] = json!({});
        doc["importers"]["apps/other"] = json!({});
        doc["snapshots"][CONSUMER]["dependencies"]["support"] = path.into();
        parse(doc)
    };
    let link = "link:apps/support";
    let base = with_link(&base, link);
    let result = adopt_plugin(&base, &with_link(&donor, link)).unwrap();
    let deps = &result.project().unwrap()["snapshots"][CONSUMER]["dependencies"];
    assert_eq!(deps["support"], link);
    assert_eq!(deps["engine"], "1.0.0");
    assert!(
        matches!(adopt_plugin(&base, &with_link(&donor, "link:apps/other")), Err(LockfileError::Conflicts(conflicts))
        if conflicts.iter().any(|c| c.kind == ConflictKind::SharedDependency && c.path == ["snapshots", CONSUMER]))
    );
}

#[test]
fn a_missing_ordinary_child_can_be_recovered_from_the_complete_merge_parent() {
    let [base, donor] = native_locks();
    let with_child = |lock: &Lockfile, complete| {
        let mut doc = lock.project().unwrap().clone();
        doc["snapshots"][CONSUMER]["dependencies"]["support"] = "1.0.0".into();
        doc["packages"]["support@1.0.0"] = json!({"resolution":{"integrity":"sha512-support"}});
        if complete {
            doc["snapshots"]["support@1.0.0"] = json!({});
        }
        parse(doc)
    };
    let cfg = config();
    let manifests = [".", APP, "apps/stable"]
        .map(|id| (id.to_owned(), manifest(&donor, id)))
        .into_iter()
        .collect();
    let context = locksmith::MergeContext {
        target: locksmith::MergeTarget::Ours,
        manifests: &manifests,
        configurations: [&cfg; 3],
        configuration: &cfg,
        patches: &BTreeMap::new(),
        registry: None,
    };
    for complete_base in [false, true] {
        let baseline = with_child(&base, complete_base);
        let installed = with_child(&donor, !complete_base);
        assert!(
            matches!(adopt_plugin(&baseline, &installed), Err(LockfileError::InvalidGraph(issues))
            if issues.iter().any(|issue| issue.path == ["snapshots",CONSUMER,"support"]))
        );
        let result = locksmith::merge(&baseline, &baseline, &installed, Some(&context)).unwrap();
        let graph = result.project().unwrap();
        assert_eq!(
            graph["snapshots"][CONSUMER]["dependencies"]["support"],
            "1.0.0"
        );
        assert!(graph["snapshots"]["support@1.0.0"].is_object());
        result.validate(Default::default()).unwrap();
    }
}
