use locksmith::{Lockfile, LockfileError, MergeContext, MergeTarget, WorkspaceConfig, merge};
use serde_json::json;
use std::collections::BTreeMap;

#[test]
fn a_v13_link_path_matching_a_registry_version_preserves_the_provider_conflict() {
    let [base, linked, published] = [
        include_str!("../fixtures/file-provider/v13-link-key/base.yaml"),
        include_str!("../fixtures/file-provider/v13-link-key/ours.yaml"),
        include_str!("../fixtures/file-provider/v13-link-key/theirs.yaml"),
    ]
    .map(|text| Lockfile::parse(text).unwrap());
    let manifests = serde_json::from_str(include_str!(
        "../fixtures/file-provider/v13-link-key/manifests.json"
    ))
    .unwrap();
    let config = WorkspaceConfig::from_pnpm_version(
        &json!({"linkWorkspacePackages": false}),
        &"13.0.0-alpha.0".parse().unwrap(),
    )
    .unwrap();
    let patches = BTreeMap::new();

    // pnpm bound the left widget to directory 1.0.0 and the right widget to registry engine@1.0.0.
    for (ours, theirs) in [(&linked, &published), (&published, &linked)] {
        for target in [MergeTarget::Ours, MergeTarget::Theirs] {
            let context = MergeContext {
                target,
                manifests: &manifests,
                configuration: &config,
                configurations: [&config; 3],
                patches: &patches,
                registry: None,
            };
            let result = merge(&base, ours, theirs, Some(&context));
            assert!(
                matches!(result, Err(LockfileError::ResolutionRequired { ref path, .. })
                    if path == &["snapshots", "widget@1.0.0(engine@1.0.0)", "engine"]),
                "{result:?}"
            );
        }
    }
}
