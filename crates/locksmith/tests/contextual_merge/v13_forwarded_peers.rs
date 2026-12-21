use super::v13_workspace_render::loaded_version;
use locksmith::{Lockfile, MergeContext, MergeTarget, WorkspaceConfig, merge};
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn each_target(
    [base, old, upgrade]: [Lockfile; 3],
    manifests: BTreeMap<String, Value>,
    config: WorkspaceConfig,
    mut check: impl FnMut(&Value, bool),
) {
    for (left, right) in [(&old, &upgrade), (&upgrade, &old)] {
        for target in [MergeTarget::Ours, MergeTarget::Theirs] {
            let result = merge(
                &base,
                left,
                right,
                Some(&MergeContext {
                    manifests: &manifests,
                    configuration: &config,
                    configurations: [&config; 3],
                    patches: &BTreeMap::new(),
                    registry: None,
                    target,
                }),
            )
            .unwrap();
            let parsed = Lockfile::parse(&result.to_yaml(Default::default()).unwrap()).unwrap();
            assert!(result.documents_equal(&parsed));
            parsed.validate(Default::default()).unwrap();
            let preferred = if target == MergeTarget::Ours {
                left
            } else {
                right
            };
            check(parsed.project().unwrap(), std::ptr::eq(preferred, &old));
        }
    }
}

#[test]
fn three_forwarded_peers_preserve_the_builds_host_and_the_other_workspaces_markers() {
    // Stock pnpm 12.30.1. Each branch added one independent marker to
    // apps/other. Both relays reach the same reader as the plugin's direct dependency.
    let locks = [
        include_str!("../fixtures/v13-forwarded-companions/base.yaml"),
        include_str!("../fixtures/v13-forwarded-companions/other.yaml"),
        include_str!("../fixtures/v13-forwarded-companions/upgrade.yaml"),
    ]
    .map(|s| Lockfile::parse(s).unwrap());
    let manifests = BTreeMap::from([
        (".".into(), json!({})),
        (
            "apps/build".into(),
            json!({"dependencies":{
                "activation":"2.0.0","compiler":"2.0.0","plugin":"2.0.0","marker":"1.0.0","aux-marker":"1.0.0"
            }}),
        ),
        (
            "apps/other".into(),
            json!({"dependencies":{"marker":"1.0.0","aux-marker":"1.0.0"}}),
        ),
        (
            "apps/local-reader".into(),
            json!({"name":"local-reader","version":"1.0.0"}),
        ),
    ]);
    let config = WorkspaceConfig::from_pnpm(&json!({"packages":["apps/*"],"dedupePeers":true,
    "minimumReleaseAge":0,"lockfile":{"format":"v13"},"overrides":{
        "compiler@2.0.0>seed":"2.0.0","aux-compiler@2.0.0>aux-seed":"2.0.0",
        "shared-relay>local-reader":"link:apps/local-reader"
    }}))
    .unwrap();
    each_target(locks, manifests, config, |doc, old| {
        let build = |path: &[&str]| loaded_version(doc, "apps/build", path);
        assert_eq!(
            build(&["plugin", "relay-left", "shared-relay"]),
            build(&["plugin", "relay-right", "shared-relay"])
        );
        for relay in ["relay-left", "relay-right"] {
            assert_eq!(
                build(&["plugin", relay, "shared-relay", "reader"]),
                build(&["plugin", "reader"])
            );
            assert_eq!(
                build(&["plugin", relay, "shared-relay", "local-reader"]),
                "link:apps/local-reader"
            );
        }
        assert_eq!(
            build(&["compiler", "host"]),
            build(&["plugin", "reader", "host"])
        );
        assert_eq!(build(&["compiler", "host", "seed"]), "2.0.0");
        for (marker, tag, selected, external) in [
            (
                "marker",
                "tag",
                "2.0.0",
                if old { "1.0.0" } else { "2.0.0" },
            ),
            (
                "aux-marker",
                "aux-tag",
                "1.0.0",
                if old { "2.0.0" } else { "1.0.0" },
            ),
        ] {
            assert_eq!(build(&[marker, tag]), selected);
            assert_eq!(build(&["plugin", "reader", marker, tag]), selected);
            assert_eq!(loaded_version(doc, "apps/other", &[marker, tag]), external);
        }
    });
}

#[test]
fn an_adopted_unbound_optional_peer_keeps_its_role_after_rendering() {
    let locks = [
        include_str!("../fixtures/v13-live-engine/base.yaml"),
        include_str!("../fixtures/v13-live-engine/other.yaml"),
        include_str!("../fixtures/v13-live-engine/upgrade.yaml"),
    ]
    .map(|s| {
        let mut raw: Value = serde_json::from_str(s).unwrap();
        let packages = &mut raw["packages"];
        let widget = &mut packages["widget@1.0.0"];
        widget["peerDependencies"]["engine"] = json!({"specifier":"^2","optional":true});
        for variant in widget["snapshots"].as_array_mut().unwrap() {
            let peers = variant["peerDependencies"].as_object_mut().unwrap();
            if peers["engine"]["version"] == "1.0.0" {
                peers.remove("engine");
            }
        }
        let selector = &mut packages["bridge@1.0.0"]["peerDependencies"]["widget"]["with"];
        if selector["engine"] == "1.0.0" {
            selector.as_object_mut().unwrap().remove("engine");
        }
        Lockfile::parse(&raw.to_string()).unwrap()
    });
    let manifests = BTreeMap::from([
        (
            ".".into(),
            json!({"dependencies":{"entry":"2.0.0","tag":"1.0.0"}}),
        ),
        ("apps/other".into(), json!({"dependencies":{"tag":"1.0.0"}})),
    ]);
    let config = WorkspaceConfig::from_pnpm_version(&json!({"packages":["apps/*"],"dedupePeers":true,
        "minimumReleaseAge":0,"lockfile":{"format":"v13"},"peerDependencyRules":{"ignoreMissing":["engine"]}}),
        &"12.30.1".parse().unwrap()).unwrap();
    each_target(locks, manifests, config, |doc, old| {
        let widget = loaded_version(doc, ".", &["entry", "bridge", "widget"]);
        let engine =
            &doc["snapshots"][format!("widget@{widget}")]["optionalDependencies"]["engine"];
        assert_eq!(engine.as_str(), (!old).then_some("2.0.0"));
    });
}
