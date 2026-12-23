use super::{ADDED, change, json, manifest};
use locksmith::{Lockfile, MergeContext, MergeTarget, WorkspaceConfig, converge, merge};
use serde_json::Value;
use std::collections::BTreeMap;

// These merges keep the tools workspace from main. The incoming branch
// removes the old consumers and adds an SDK with an automatically installed peer.
fn merge_with_target_tools(inputs: [&str; 3], pnpm: &str) -> Lockfile {
    let [ancestor, target, incoming] = inputs.map(|yaml| Lockfile::parse(yaml).unwrap());
    let doc = incoming.project().unwrap();
    let mut manifests: BTreeMap<_, _> = doc["importers"]
        .as_object()
        .unwrap()
        .keys()
        .map(|id| (id.clone(), manifest(doc, id)))
        .collect();
    manifests.insert(
        "apps/tools".into(),
        manifest(target.project().unwrap(), "apps/tools"),
    );
    let mut settings = json!({
        "autoInstallPeers": true, "dedupePeers": true,
        "dedupePeerDependents": false, "resolvePeersFromWorkspaceRoot": false
    });
    if pnpm == "12.29.0" {
        settings["lockfile"] = json!({"format": "v13"});
    }
    let config = WorkspaceConfig::from_pnpm_version(&settings, &pnpm.parse().unwrap()).unwrap();
    let context = MergeContext {
        target: MergeTarget::Ours,
        manifests: &manifests,
        configuration: &config,
        configurations: [&config; 3],
        patches: &BTreeMap::new(),
        registry: None,
    };
    merge(&ancestor, &target, &incoming, Some(&context)).unwrap()
}

fn sdk_children<'a>(lock: &'a Lockfile, importer: &str) -> &'a Value {
    let doc = lock.project().unwrap();
    let pin = doc["importers"][importer]["dependencies"]["sdk"]["version"]
        .as_str()
        .unwrap();
    &doc["snapshots"][format!("sdk@{pin}")]["dependencies"]
}

fn panel_clock<'a>(lock: &'a Lockfile, importer: &str) -> &'a Value {
    let panel = sdk_children(lock, importer)["panel"].as_str().unwrap();
    &lock.project().unwrap()["snapshots"][format!("panel@{panel}")]["dependencies"]["clock"]
}

#[test]
fn an_unavailable_historical_clock_does_not_choose_between_other_installed_clocks() {
    let merged = merge_with_target_tools(
        [
            include_str!("../../fixtures/historical-provider/unavailable-ancestor.yaml"),
            include_str!("../../fixtures/historical-provider/unavailable-target.yaml"),
            include_str!("../../fixtures/historical-provider/unavailable-incoming.yaml"),
        ],
        "10.33.2",
    );
    // Archive's panel used clock@1.5.0. Only 1.0.0 and 1.3.0 remain
    // installed by tools, so neither has evidence to replace the incoming 2.0.0.
    let snapshots = &merged.project().unwrap()["snapshots"];
    assert_eq!(snapshots["spare@1.0.0"]["dependencies"]["clock"], "1.0.0");
    assert_eq!(snapshots["extra@1.0.0"]["dependencies"]["clock"], "1.3.0");
    assert_eq!(panel_clock(&merged, "apps/feature"), ADDED);
}

#[test]
fn an_exact_historical_panel_needs_a_clock_reachable_from_a_current_workspace() {
    for (target, installed, clock) in [
        (
            include_str!("../../fixtures/historical-provider/live-target.yaml"),
            include_str!("../../fixtures/historical-provider/live-installed.yaml"),
            "1.5.0",
        ),
        (
            include_str!("../../fixtures/historical-provider/orphan-target.yaml"),
            include_str!("../../fixtures/historical-provider/orphan-installed.yaml"),
            "2.0.0",
        ),
    ] {
        let target = Lockfile::parse(target).unwrap();
        let installed = Lockfile::parse(installed).unwrap();
        let old_archive = manifest(target.project().unwrap(), "apps/archive");
        let new_feature = manifest(installed.project().unwrap(), "apps/feature");
        let empty = json!({});
        let changes = [
            change("apps/archive", &old_archive, &empty),
            change("apps/feature", &empty, &new_feature),
        ];
        let output = converge(&target, &installed, &changes, Default::default()).unwrap();
        // The default orphan policy keeps these records in both outputs.
        // Only the first still has an importer pointing to keep.
        let snapshots = &output.project().unwrap()["snapshots"];
        assert_eq!(snapshots["keep@1.0.0"]["dependencies"]["clock"], "1.5.0");
        assert_eq!(panel_clock(&output, "apps/feature"), clock);
    }
}

#[test]
fn v13_reuses_a_historical_clock_only_with_the_same_inherited_runtime() {
    for (incoming, engine, clock) in [
        (
            include_str!("../../fixtures/historical-provider/below-same-engine.yaml"),
            "1.0.0",
            "1.5.0",
        ),
        (
            include_str!("../../fixtures/historical-provider/below-different-engine.yaml"),
            "2.0.0",
            "2.0.0",
        ),
    ] {
        let merged = merge_with_target_tools(
            [
                include_str!("../../fixtures/historical-provider/below-ancestor.yaml"),
                include_str!("../../fixtures/historical-provider/below-target.yaml"),
                incoming,
            ],
            "12.29.0",
        );
        // Both SDKs supply runtime@1.0.0. Its own engine peer distinguishes
        // the two concrete instances inherited by the panel's nested dependency.
        let published = Lockfile::parse(&merged.to_yaml(Default::default()).unwrap()).unwrap();
        assert_eq!(sdk_children(&published, "apps/new")["engine"], engine);
        assert_eq!(panel_clock(&published, "apps/new"), clock);
    }
}
