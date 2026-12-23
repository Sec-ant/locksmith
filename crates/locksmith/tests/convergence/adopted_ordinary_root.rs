mod native_formats;
mod source_evidence;

use super::{change, lock, parse};
use locksmith::{ConvergeOptions, Lockfile, LockfileError, WorkspaceConfig, converge};
use serde_json::{Value, json};
use std::collections::BTreeMap;

const PLUGIN: &str = "1.0.0(engine@2.0.0)";
const OLD: &str = "1.0.0(engine@2.0.0)";
const NEW: &str = "1.1.0(engine@2.0.0)";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Scenario {
    Shared,
    Opposed,
    RenamedRoot,
    NoWitness,
    Os,
    Node,
    ExistingUnmet,
    AllowedOld,
}

fn workspace(installed: bool, case: Scenario) -> Source {
    workspace_with_engine(installed, case, "2.0.0")
}

fn workspace_with_engine(installed: bool, case: Scenario, engine: &str) -> Source {
    let old = format!("1.0.0(engine@{engine})");
    let new = format!("1.1.0(engine@{engine})");
    let record = |spec: &str, raw: &str| json!({"specifier":spec,"version":raw});
    let mut importers = json!({
        ".":{},
        "lint-config":{},
        "node-cli":{"dependencies":{"plugin":record("1.0.0",&old),"other-tool":record("1.0.0","1.0.0")}},
        "legacy":{},
        "unrelated":{"dependencies":{"utility":record("1.1.0",&new)}}
    });
    if case != Scenario::NoWitness {
        importers["lint-config"]["devDependencies"]["utility"] = record("1.1.0", &new);
    }
    if !installed && case == Scenario::RenamedRoot {
        importers["lint-config"]["devDependencies"]["previous-name"] =
            record("npm:plugin@1.0.0", &format!("plugin@{old}"));
    }
    let id = if installed { "lint-config" } else { "legacy" };
    importers[id]["dependencies"]["plugin"] = record("1.0.0", &old);
    if case == Scenario::Opposed {
        importers["node-cli"]["dependencies"]["old-utility"] =
            record("npm:utility@1.0.0", &format!("utility@{old}"));
    }
    let sources = if installed { &new } else { &old };
    let snapshots = json!({
        format!("plugin@{old}"):{"dependencies":{"utility":sources},"transitivePeerDependencies":["engine"]},
        "other-tool@1.0.0":{"dependencies":{"utility":old}},
        format!("utility@{old}"):{"dependencies":{"engine":engine}},
        format!("utility@{new}"):{"dependencies":{"engine":engine}},
        format!("engine@{engine}"):{}
    });
    let mut doc = lock(importers, snapshots).project().unwrap().clone();
    doc["settings"] = json!({"autoInstallPeers":true,"excludeLinksFromLockfile":false});
    doc["packages"]["utility@1.0.0"]["peerDependencies"] = json!({"engine":"^1"});
    doc["packages"]["utility@1.1.0"]["peerDependencies"] = json!({"engine":"^2"});
    doc["packages"]["utility@1.0.0"]["engines"] = json!({"node":">=18"});
    doc["packages"]["utility@1.1.0"]["engines"] = json!({"node":"^20.19.0 || ^22.13.0 || >=24"});
    if case == Scenario::Os {
        doc["packages"]["utility@1.1.0"]["os"] = json!(["darwin"]);
    }
    if case == Scenario::ExistingUnmet {
        for k in ["utility@1.0.0", "utility@1.1.0"] {
            doc["packages"][k]["peerDependencies"]["renderer"] = "1".into();
        }
    }
    let roots = manifests(
        &doc,
        if case == Scenario::Node {
            ">=20.0.0"
        } else {
            ">=24.0.0"
        },
    );
    (parse(doc), roots)
}

fn manifests(doc: &Value, node_range: &str) -> BTreeMap<String, Value> {
    let mut manifests = BTreeMap::new();
    for (id, importer) in doc["importers"].as_object().unwrap() {
        let mut manifest = json!({});
        for group in ["dependencies", "devDependencies"] {
            for (name, pin) in importer[group].as_object().into_iter().flatten() {
                manifest[group][name] = pin["specifier"].clone();
            }
        }
        manifests.insert(id.clone(), manifest);
    }
    manifests.get_mut(".").unwrap()["engines"]["node"] = node_range.into();
    manifests
}

type Source = (Lockfile, BTreeMap<String, Value>);

fn reconcile(case: Scenario) -> Result<Lockfile, LockfileError> {
    run_sources(
        workspace(false, case),
        workspace(true, case),
        &configuration(case),
    )
}

fn configuration(case: Scenario) -> WorkspaceConfig {
    let mut rules = json!({});
    if case == Scenario::AllowedOld {
        rules["peerDependencyRules"] = json!({"allowedVersions":{"utility@1.0.0>engine":"2"}});
    }
    WorkspaceConfig::from_pnpm_version(&rules, &"12.3.4".parse().unwrap()).unwrap()
}

fn run_sources(
    (base, before): Source,
    (native, after): Source,
    cfg: &WorkspaceConfig,
) -> Result<Lockfile, LockfileError> {
    let changes = before
        .iter()
        .map(|(id, m)| change(id, m, &after[id]))
        .collect::<Vec<_>>();
    converge(
        &base,
        &native,
        &changes,
        ConvergeOptions {
            configuration: Some(cfg),
            baseline_configuration: Some(cfg),
            ..Default::default()
        },
    )
}

#[test]
fn an_added_workspace_plugin_can_use_its_independently_pinned_ordinary_child() {
    let out = reconcile(Scenario::Shared).unwrap();
    let parsed = Lockfile::parse(&out.to_yaml(Default::default()).unwrap()).unwrap();
    parsed.validate(Default::default()).unwrap();
    let doc = parsed.project().unwrap();
    let installed = &doc["importers"]["lint-config"];
    let plugin = installed["dependencies"]["plugin"]["version"]
        .as_str()
        .unwrap();
    let utility = installed["devDependencies"]["utility"]["version"]
        .as_str()
        .unwrap();
    assert_eq!(
        doc["importers"]["node-cli"]["dependencies"]["plugin"]["version"],
        plugin
    );
    assert_eq!(
        doc["snapshots"][format!("plugin@{plugin}")]["dependencies"]["utility"],
        utility
    );
    assert_eq!(utility, NEW);
    assert_eq!(
        doc["snapshots"]["other-tool@1.0.0"]["dependencies"]["utility"],
        OLD
    );
}

#[test]
fn independent_root_reuse_preserves_competing_pins_and_peer_or_platform_constraints() {
    for case in [
        Scenario::Opposed,
        Scenario::RenamedRoot,
        Scenario::NoWitness,
        Scenario::Os,
        Scenario::Node,
        Scenario::ExistingUnmet,
        Scenario::AllowedOld,
    ] {
        let Err(LockfileError::Conflicts(conflicts)) = reconcile(case) else {
            panic!("expected a shared plugin conflict for {case:?}");
        };
        assert!(
            conflicts
                .iter()
                .any(|c| c.path == ["snapshots", &format!("plugin@{PLUGIN}")]),
            "{case:?}"
        );
    }
}
