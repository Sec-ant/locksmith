use super::parse;
use locksmith::{Lockfile, MergeContext, MergeTarget, WorkspaceConfig, merge};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub(super) fn live_engine(lock: &Lockfile) -> &str {
    let doc = lock.project().unwrap();
    let entry_pin = doc["importers"]["."]["dependencies"]["entry"]["version"]
        .as_str()
        .unwrap();
    let entry = &doc["snapshots"][format!("entry@{entry_pin}")];
    let bridge_pin = entry["dependencies"]["bridge"].as_str().unwrap();
    let bridge = &doc["snapshots"][format!("bridge@{bridge_pin}")];
    let widget_pin = bridge["dependencies"]["widget"].as_str().unwrap();
    let widget = &doc["snapshots"][format!("widget@{widget_pin}")];
    assert_eq!(
        doc["packages"]["widget@1.0.0"]["peerDependencies"]["engine"],
        "^2"
    );
    widget["dependencies"]["engine"].as_str().unwrap()
}

fn check_live_engine(rules: Value, target: MergeTarget, expected: &str) {
    let [base, other, upgrade] = [
        include_str!("../../fixtures/v13-live-engine/base.yaml"),
        include_str!("../../fixtures/v13-live-engine/other.yaml"),
        include_str!("../../fixtures/v13-live-engine/upgrade.yaml"),
    ]
    .map(|raw| Lockfile::parse(raw).unwrap());
    for source in [&base, &other, &upgrade] {
        assert_eq!(live_engine(source), "2.0.0");
    }
    let manifests = BTreeMap::from([
        (
            ".".into(),
            json!({"dependencies":{"entry":"2.0.0","tag":"1.0.0"}}),
        ),
        ("apps/other".into(), json!({"dependencies":{"tag":"1.0.0"}})),
    ]);
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"packages":["apps/*"],"lockfile":{"format":"v13"},"dedupePeers":true,
            "minimumReleaseAge":0,"peerDependencyRules":rules}),
        &"12.30.1".parse().unwrap(),
    )
    .unwrap();
    let result = merge(
        &base,
        &other,
        &upgrade,
        Some(&MergeContext {
            target,
            manifests: &manifests,
            configuration: &config,
            configurations: [&config; 3],
            registry: None,
            patches: &BTreeMap::new(),
        }),
    )
    .unwrap();
    let rendered = Lockfile::parse(&result.to_yaml(Default::default()).unwrap()).unwrap();
    assert_eq!(live_engine(&rendered), expected);
}

#[test]
fn removing_the_archive_preserves_the_live_peer_range_under_either_merge_target() {
    for target in [MergeTarget::Ours, MergeTarget::Theirs] {
        check_live_engine(json!({}), target, "2.0.0");
    }
}

#[test]
fn the_older_engine_remains_eligible_when_allowed_by_the_workspaces_scoped_peer_rule() {
    check_live_engine(
        json!({"allowedVersions":{"widget@1>engine":"1"}}),
        MergeTarget::Ours,
        "1.0.0",
    );
}

#[test]
fn the_reporters_paint_loads_the_workspace_color_selected_by_its_importer() {
    let base =
        Lockfile::parse(include_str!("../../fixtures/linked-color-merge/base.yaml")).unwrap();
    let upgrade = Lockfile::parse(include_str!(
        "../../fixtures/linked-color-merge/upgrade.yaml"
    ))
    .unwrap();
    let manifests = serde_json::from_str(include_str!(
        "../../fixtures/linked-color-merge/manifests.json"
    ))
    .unwrap();
    let mut other = base.project().unwrap().clone();
    other["importers"]["apps/other"] =
        json!({"dependencies":{"marker":{"specifier":"1.0.0","version":"1.0.0"}}});
    let other = parse(other);
    let config = WorkspaceConfig::from_pnpm(
        &json!({"packages":["apps/*","libs/*"],"dedupePeers":true,"minimumReleaseAge":0}),
    )
    .unwrap();
    for target in [MergeTarget::Ours, MergeTarget::Theirs] {
        let result = merge(
            &base,
            &other,
            &upgrade,
            Some(&MergeContext {
                target,
                manifests: &manifests,
                configuration: &config,
                configurations: [&config; 3],
                patches: &BTreeMap::new(),
                registry: None,
            }),
        )
        .unwrap();
        let rendered = Lockfile::parse(&result.to_yaml(Default::default()).unwrap()).unwrap();
        let doc = rendered.project().unwrap();
        let roots = &doc["importers"]["apps/tools"]["dependencies"];
        let reporter = roots["reporter"]["version"].as_str().unwrap();
        let runner = doc["snapshots"][format!("reporter@{reporter}")]["dependencies"]["runner"]
            .as_str()
            .unwrap();
        let paint = doc["snapshots"][format!("runner@{runner}")]["dependencies"]["paint"]
            .as_str()
            .unwrap();
        assert_eq!(roots["color"]["version"], "link:../../libs/color-2.0.0");
        assert_eq!(
            doc["snapshots"][format!("paint@{paint}")]["dependencies"]["color"],
            "link:libs/color-2.0.0"
        );
    }
}
