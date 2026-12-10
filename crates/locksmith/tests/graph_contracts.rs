#[path = "support/graph/mod.rs"]
mod graph;
#[path = "support/graph/records.rs"]
mod records;

use graph::scopes::{Scope, ScopedGraph};
use graph::{GraphCase, PeerEdit, check_graph, check_peer_edit};
use locksmith::{MergeContext, MergeTarget, WorkspaceConfig, merge};
use proptest::{collection::vec, prelude::*, test_runner::FileFailurePersistence};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

proptest! {
    #![proptest_config(ProptestConfig {
        failure_persistence: Some(Box::new(FileFailurePersistence::WithSource("regressions"))),
        ..Default::default()
    })]

    #[test]
    fn graph_operations_preserve_declared_edges_and_reachability(
        nodes in vec((0u8..3, 0u8..64), 2..=6),
        roots in vec(0u8..64, 1..=3),
        left in 0u8..64,
        right in 0u8..64,
    ) {
        let (versions, edges) = nodes.into_iter().unzip();
        check_graph(&GraphCase { versions, roots, edges, left, right });
    }

    #[test]
    fn local_edits_respect_each_workspace_and_nested_provider_scope(
        before in vec((0u8..3, prop::option::of(0u8..3)), 2..=4),
        edit in any::<prop::sample::Index>(),
        delta in 1u8..3, accent in prop::option::of(0u8..3),
        shadow in vec(prop::option::of(0u8..3), 1..=3),
        cycle in any::<bool>(), auto_install in any::<bool>(),
        reverse_overrides in any::<bool>(), last_override_wins in any::<bool>(),
    ) {
        let scopes: Vec<_> = before.into_iter().map(|(host,accent)|Scope{host,accent}).collect();
        let edited=edit.index(scopes.len());
        let change=Scope{host:(scopes[edited].host+delta)%3, accent};
        graph::check_scopes(&ScopedGraph{shadow,cycle,auto_install,reverse_overrides,last_override_wins}, &scopes, edited, change);
    }

    #[test]
    fn final_patch_selects_the_right_artifact_in_each_workspace_peer_scope(
        hosts in vec(0u8..3, 1..=3),
        direct in any::<bool>(),
        optional in any::<bool>(),
        catalog in any::<bool>(),
        patch in "[a-z]{1,12}",
        donor_is_ours in any::<bool>(),
    ) {
        let case = PeerEdit {
            workspaces: hosts.len() as u8, before: 0, after: 0, direct, optional, catalog,
        };
        let old_hash = format!("{:x}", Sha256::digest(b"previous patch\n"));
        let hash = format!("{:x}", Sha256::digest(patch.as_bytes()));
        let old = case.lock(&hosts, 0, Some(&old_hash));
        let updated = case.lock(&hosts, 0, Some(&hash));
        let patches = BTreeMap::from([("host.patch".into(), patch)]);
        let mut settings = json!({"patchedDependencies":{"host":"host.patch"}});
        if catalog {
            settings["catalog"] = json!({"consumer":"1.0.0"});
        }
        let config = WorkspaceConfig::from_pnpm(&settings).unwrap();
        let manifests = case.manifests();
        let context = MergeContext {
            // Prefer the branch carrying the stale patch to exercise artifact selection.
            target: if donor_is_ours { MergeTarget::Theirs } else { MergeTarget::Ours },
            manifests: &manifests,
            configurations: [&config; 3],
            configuration: &config,
            patches: &patches,
            registry: None,
        };
        let (ours, theirs) = if donor_is_ours { (&updated, &old) } else { (&old, &updated) };
        let out = merge(&old, ours, theirs, Some(&context)).unwrap();
        out.validate_workspace(
            &manifests, &Default::default(), &config, &patches, Default::default(), |_| Ok(None),
        ).unwrap();
        case.assert_peer_instances(updated.project().unwrap(), out.project().unwrap());
        for (path, minor) in manifests.keys().zip(hosts) {
            let provider = format!("1.{minor}.0(patch_hash={hash})");
            case.assert_workspace(out.project().unwrap(), path, &provider, "1.0.0");
        }
    }
}

#[test]
fn cyclic_peer_backedges_keep_the_provider_of_the_edited_workspace() {
    let graph = ScopedGraph {
        shadow: vec![Some(1)],
        cycle: true,
        auto_install: false,
        reverse_overrides: false,
        last_override_wins: false,
    };
    graph::check_scopes(
        &graph,
        &[
            Scope {
                host: 0,
                accent: None,
            },
            Scope {
                host: 1,
                accent: Some(1),
            },
        ],
        1,
        Scope {
            host: 0,
            accent: Some(0),
        },
    );
}

#[test]
fn global_overrides_rebind_peers_and_retain_unrelated_pins() {
    for workspaces in 1..=3 {
        for before in 0..3 {
            for after in 0..3 {
                for direct in [false, true] {
                    for optional in [false, true] {
                        for catalog in [false, true] {
                            check_peer_edit(&PeerEdit {
                                workspaces,
                                before,
                                after,
                                optional,
                                direct,
                                catalog,
                            });
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn a_scoped_closure_does_not_claim_unrelated_records_are_checked() {
    let text = r#"lockfileVersion: '9.0'
# Keep the source available for a later repair.
importers:
  .:
    dependencies:
      host: {specifier: 1.0.0, version: 1.0.0}
packages:
  host@1.0.0: {resolution: {}}
  stale@1.0.0: {resolution: {}}
snapshots:
  host@1.0.0: {}
  stale@1.0.0: {dependencies: {missing: 1.0.0}}
"#;
    let lock = locksmith::Lockfile::parse(text).unwrap();
    let closure = lock.dependency_closure(".").unwrap();
    assert_eq!(closure.snapshots, ["host@1.0.0".to_owned()].into());
    let error = lock
        .validate(locksmith::ValidateOptions::default())
        .unwrap_err();
    assert!(
        matches!(error, locksmith::LockfileError::InvalidGraph(issues)
        if issues.iter().any(|issue| issue.path == ["snapshots","stale@1.0.0","missing"]))
    );
    let strict = lock
        .validate(locksmith::ValidateOptions {
            no_orphans: true,
            ..Default::default()
        })
        .unwrap_err();
    assert!(
        matches!(strict, locksmith::LockfileError::InvalidGraph(issues)
        if issues.iter().any(|issue| issue.path == ["snapshots","stale@1.0.0","missing"])
            && issues.iter().any(|issue| issue.path == ["snapshots","stale@1.0.0"] && issue.message == "unreachable snapshot")
            && issues.iter().any(|issue| issue.path == ["packages","stale@1.0.0"] && issue.message == "unreachable package"))
    );
    assert_eq!(
        lock.to_yaml(locksmith::FormatOptions::default()).unwrap(),
        text
    );
}
