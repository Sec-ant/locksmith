mod canonical_output;
mod orphan_removal;

use locksmith::{
    ConvergeOptions, FormatOptions, Lockfile, ManifestChange, ValidateOptions, WorkspaceConfig,
    converge, merge,
};
use serde_json::json;
use std::collections::BTreeMap;

#[test]
fn pnpm_9_to_12_fixtures_are_canonical_and_orphan_free() {
    for (name, text) in [
        (
            "base",
            include_str!("../fixtures/concurrent-additions/base.yaml"),
        ),
        (
            "ours",
            include_str!("../fixtures/concurrent-additions/ours.yaml"),
        ),
        (
            "theirs",
            include_str!("../fixtures/concurrent-additions/theirs.yaml"),
        ),
    ] {
        let lock = Lockfile::parse(text).unwrap();
        lock.validate(ValidateOptions {
            no_orphans: true,
            canonical: true,
            ..Default::default()
        })
        .unwrap_or_else(|err| panic!("{name} failed canonical validation: {err}"));
        assert_eq!(
            lock.to_yaml(FormatOptions {
                canonical: true,
                ..Default::default()
            })
            .unwrap(),
            text,
            "{name} canonical rendering mismatch"
        );
    }
}

#[test]
fn non_string_transitive_peer_dependencies_rejected_without_panicking() {
    let invalid = "\
lockfileVersion: '9.0'

importers:

  .:
    dependencies:
      a:
        specifier: 1.0.0
        version: 1.0.0

packages:

  a@1.0.0:
    resolution: {integrity: sha512-a}

snapshots:

  a@1.0.0:
    transitivePeerDependencies:
      - 123
";
    let err = Lockfile::parse(invalid).unwrap_err();
    assert_eq!(err.code(), "INVALID_GRAPH");
}

#[test]
fn duplicate_snapshot_recovery_validates_peer_declarations_without_panicking() {
    let duplicate_with_bad_peers = "\
lockfileVersion: '9.0'
importers:
  .:
    dependencies:
      a:
        specifier: 1.0.0
        version: 1.0.0
packages:
  a@1.0.0:
    resolution: {integrity: sha512-a}
    peerDependencies:
      host: 123
snapshots:
  a@1.0.0: {}
  a@1.0.0:
    optional: true
";
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies": {"a": "1.0.0"}}))]);
    let cfg = WorkspaceConfig::default();
    let err = merge(
        duplicate_with_bad_peers,
        duplicate_with_bad_peers,
        duplicate_with_bad_peers,
        Some(&locksmith::MergeContext {
            target: locksmith::MergeTarget::Ours,
            manifests: &manifests,
            configurations: [&cfg, &cfg, &cfg],
            configuration: &cfg,
            patches: &BTreeMap::new(),
            registry: None,
        }),
    )
    .unwrap_err();
    assert_eq!(err.code(), "INVALID_GRAPH");
}

#[test]
fn converge_validates_baseline_even_with_baseline_configuration() {
    let broken_baseline = Lockfile::parse(
        "\
lockfileVersion: '9.0'
importers:
  .:
    dependencies:
      a:
        specifier: 1.0.0
        version: 1.0.0
packages: {}
snapshots: {}
",
    )
    .unwrap();
    let valid_candidate = Lockfile::parse(
        "\
lockfileVersion: '9.0'
importers:
  .:
    dependencies:
      a:
        specifier: 1.0.0
        version: 1.0.0
packages:
  a@1.0.0:
    resolution: {integrity: sha512-a}
snapshots:
  a@1.0.0: {}
",
    )
    .unwrap();
    let cfg = WorkspaceConfig::default();
    let manifest = json!({"dependencies": {"a": "1.0.0"}});
    let err = converge(
        &broken_baseline,
        &valid_candidate,
        &[ManifestChange {
            importer: ".",
            before: Some(&manifest),
            after: Some(&manifest),
        }],
        ConvergeOptions {
            baseline_configuration: Some(&cfg),
            configuration: Some(&cfg),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert_eq!(err.code(), "INVALID_GRAPH");
}
