use locksmith::{Lockfile, MergeContext, MergeTarget, WorkspaceConfig, merge};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub(super) fn loaded_version<'a>(doc: &'a Value, importer: &str, path: &[&str]) -> &'a str {
    let mut pin = doc["importers"][importer]["dependencies"][path[0]]["version"]
        .as_str()
        .unwrap();
    for edge in path.windows(2) {
        let parent = format!("{}@{pin}", edge[0]);
        pin = doc["snapshots"][parent]["dependencies"][edge[1]]
            .as_str()
            .unwrap();
    }
    pin
}

#[test]
fn rendered_v13_merge_keeps_the_host_and_forwarded_color_selected_by_each_workspace() {
    // Stock pnpm 12.30.1 produced all three files. The other branch adds a
    // workspace dependency while the upgrade changes the app host and tools color.
    let [base, other, upgrade] = [
        include_str!("../fixtures/v13-workspace-peer-merge/base.yaml"),
        include_str!("../fixtures/v13-workspace-peer-merge/other.yaml"),
        include_str!("../fixtures/v13-workspace-peer-merge/upgrade.yaml"),
    ]
    .map(|text| Lockfile::parse(text).unwrap());
    let manifests = BTreeMap::from([
        (
            ".".into(),
            json!({"dependencies":{"host":"2.0.0","plugin":"1.0.0"}}),
        ),
        (
            "apps/app".into(),
            json!({"dependencies":{"host":"2.0.0","plugin":"1.0.0"}}),
        ),
        (
            "apps/other".into(),
            json!({"dependencies":{"marker":"1.0.0"}}),
        ),
        (
            "apps/tools".into(),
            json!({"dependencies":{"bundle":"*","color":"2.0.0","marker":"1.0.0","reporter":"1.0.0"}}),
        ),
    ]);
    let cfg = WorkspaceConfig::from_pnpm(&json!({"packages":["apps/*"],"dedupePeers":true,"lockfile":{"format":"v13"},"minimumReleaseAge":0})).unwrap();
    for (parents, target) in [
        ([&other, &upgrade], MergeTarget::Ours),
        ([&other, &upgrade], MergeTarget::Theirs),
        ([&upgrade, &other], MergeTarget::Ours),
        ([&upgrade, &other], MergeTarget::Theirs),
    ] {
        let result = merge(
            &base,
            parents[0],
            parents[1],
            Some(&MergeContext {
                target,
                manifests: &manifests,
                configuration: &cfg,
                configurations: [&cfg; 3],
                patches: &BTreeMap::new(),
                registry: None,
            }),
        )
        .unwrap();
        let text = result.to_yaml(Default::default()).unwrap();
        let rendered = Lockfile::parse(&text).unwrap();
        rendered.validate(Default::default()).unwrap();
        let doc = rendered.project().unwrap();
        for (id, nested, direct) in [
            ("apps/app", &["plugin", "partner", "host"][..], "host"),
            (
                "apps/tools",
                &["reporter", "runner", "paint", "color"][..],
                "color",
            ),
        ] {
            assert_eq!(
                loaded_version(doc, id, nested),
                loaded_version(doc, id, &[direct])
            );
            assert_eq!(loaded_version(doc, id, &[direct]), "2.0.0");
        }
        assert_eq!(loaded_version(doc, "apps/other", &["marker"]), "1.0.0");
    }
}
