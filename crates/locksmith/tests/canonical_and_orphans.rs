use std::collections::BTreeMap;

use locksmith::{
    ConvergeOptions, DocumentKind, FormatOptions, Lockfile, LockfileError, ManifestChange,
    RepairContext, ValidateOptions, WorkspaceConfig, converge, merge, repair,
};
use serde_json::json;

#[test]
fn pnpm_9_to_12_fixtures_are_canonical_and_orphan_free() {
    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    for version in ["pnpm9", "pnpm10", "pnpm11", "pnpm12"] {
        for name in ["base.yaml", "ours.yaml", "theirs.yaml"] {
            let path = manifest_dir.join("tests/fixtures").join(version).join(name);
            let text = std::fs::read_to_string(&path).unwrap();
            let lock = Lockfile::parse(&text).unwrap();
            lock.validate(ValidateOptions {
                no_orphans: true,
                canonical: true,
            })
            .unwrap_or_else(|err| panic!("{version}/{name} failed canonical validation: {err}"));
            assert_eq!(
                lock.to_yaml(FormatOptions { canonical: true }).unwrap(),
                text,
                "{version}/{name} canonical rendering mismatch"
            );
        }
    }
}

#[test]
fn validate_no_orphans_detects_unreachable_project_and_environment_records() {
    let yaml = "\
lockfileVersion: '9.0'

importers:

  .:
    dependencies:
      live:
        specifier: 1.0.0
        version: 1.0.0

packages:

  live@1.0.0:
    resolution: {integrity: sha512-live}

  orphan@1.0.0:
    resolution: {integrity: sha512-orphan}

snapshots:

  live@1.0.0: {}

  orphan@1.0.0: {}
";
    let lock = Lockfile::parse(yaml).unwrap();
    lock.validate(ValidateOptions::default()).unwrap();
    let Err(LockfileError::InvalidGraph(issues)) = lock.validate(ValidateOptions {
        no_orphans: true,
        canonical: false,
    }) else {
        panic!("expected orphan validation error");
    };
    assert!(
        issues
            .iter()
            .any(|i| i.document == DocumentKind::Project && i.path == ["packages", "orphan@1.0.0"])
    );
    assert!(
        issues
            .iter()
            .any(|i| i.document == DocumentKind::Project && i.path == ["snapshots", "orphan@1.0.0"])
    );

    let multi = "\
---
lockfileVersion: '9.0'

importers:

  .:
    configDependencies:
      cfg:
        specifier: 1.0.0
        version: 1.0.0

packages:

  cfg@1.0.0:
    resolution: {integrity: sha512-cfg}

  env-orphan@1.0.0:
    resolution: {integrity: sha512-env-orphan}

snapshots:

  cfg@1.0.0: {}

  env-orphan@1.0.0: {}
---
lockfileVersion: '9.0'

importers:

  .: {}
";
    let multi_lock = Lockfile::parse(multi).unwrap();
    multi_lock.validate(ValidateOptions::default()).unwrap();
    let Err(LockfileError::InvalidGraph(issues)) = multi_lock.validate(ValidateOptions {
        no_orphans: true,
        canonical: false,
    }) else {
        panic!("expected environment orphan validation error");
    };
    assert!(issues.iter().any(|i| {
        i.document == DocumentKind::Environment && i.path == ["packages", "env-orphan@1.0.0"]
    }));
    assert!(issues.iter().any(|i| {
        i.document == DocumentKind::Environment && i.path == ["snapshots", "env-orphan@1.0.0"]
    }));
}

#[test]
fn repair_no_orphans_cleans_broken_unreachable_orphans_so_validate_passes() {
    let broken_orphan = "\
lockfileVersion: '9.0'

importers:

  .:
    dependencies:
      live:
        specifier: 1.0.0
        version: 1.0.0

packages:

  live@1.0.0:
    resolution: {integrity: sha512-live}

  orphan@1.0.0:
    resolution: {integrity: sha512-orphan}

snapshots:

  live@1.0.0: {}

  orphan@1.0.0:
    dependencies:
      missing-dep: 9.9.9
";
    let manifests = BTreeMap::from([(".".into(), json!({"dependencies": {"live": "1.0.0"}}))]);
    let config = WorkspaceConfig::default();

    // Default repair preserves unreachable orphans (including broken ones).
    let default_repaired = repair(
        broken_orphan,
        &RepairContext {
            manifests: &manifests,
            configuration: &config,
            patches: &BTreeMap::new(),
            parents: &[],
            registry: None,
            no_orphans: false,
        },
    )
    .unwrap();
    assert_eq!(
        default_repaired.to_yaml(FormatOptions::default()).unwrap(),
        broken_orphan
    );
    assert!(
        default_repaired
            .validate(ValidateOptions::default())
            .is_err()
    );

    // repair --no-orphans prunes the unreachable broken orphan so validation passes.
    let pruned = repair(
        broken_orphan,
        &RepairContext {
            manifests: &manifests,
            configuration: &config,
            patches: &BTreeMap::new(),
            parents: &[],
            registry: None,
            no_orphans: true,
        },
    )
    .unwrap();
    let project = pruned.project().unwrap();
    assert!(project["snapshots"].get("orphan@1.0.0").is_none());
    assert!(project["packages"].get("orphan@1.0.0").is_none());
    assert!(project["snapshots"].get("live@1.0.0").is_some());
    pruned
        .validate(ValidateOptions {
            no_orphans: true,
            canonical: false,
        })
        .unwrap();
    let canonical = pruned.to_yaml(FormatOptions { canonical: true }).unwrap();
    Lockfile::parse(&canonical)
        .unwrap()
        .validate(ValidateOptions {
            no_orphans: true,
            canonical: true,
        })
        .unwrap();
}

#[test]
fn converge_no_orphans_prunes_preexisting_orphans_even_without_manifest_edits() {
    let baseline_yaml = "\
lockfileVersion: '9.0'

importers:

  .:
    dependencies:
      live:
        specifier: 1.0.0
        version: 1.0.0

packages:

  live@1.0.0:
    resolution: {integrity: sha512-live}

  old-orphan@1.0.0:
    resolution: {integrity: sha512-orphan}

snapshots:

  live@1.0.0: {}

  old-orphan@1.0.0: {}
";
    let baseline = Lockfile::parse(baseline_yaml).unwrap();
    let manifest = json!({"dependencies": {"live": "1.0.0"}});
    let changes = [ManifestChange {
        importer: ".",
        before: Some(&manifest),
        after: Some(&manifest),
    }];

    // Default converge leaves pre-existing orphans untouched.
    let kept = converge(&baseline, &baseline, &changes, ConvergeOptions::default()).unwrap();
    assert!(
        kept.project().unwrap()["snapshots"]
            .get("old-orphan@1.0.0")
            .is_some()
    );

    // converge --no-orphans prunes pre-existing orphans even on the no-change path.
    let pruned = converge(
        &baseline,
        &baseline,
        &changes,
        ConvergeOptions {
            no_orphans: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        pruned.project().unwrap()["snapshots"]
            .get("old-orphan@1.0.0")
            .is_none()
    );
    assert!(
        pruned.project().unwrap()["packages"]
            .get("old-orphan@1.0.0")
            .is_none()
    );
    pruned
        .validate(ValidateOptions {
            no_orphans: true,
            canonical: false,
        })
        .unwrap();
}

#[test]
fn canonical_validates_key_order_formatting_and_preserves_overrides_order() {
    // Valid canonical lockfile with deliberately non-alphabetical overrides.
    let valid = "\
lockfileVersion: '9.0'

settings:
  autoInstallPeers: true
  excludeLinksFromLockfile: false

catalogs:
  default:
    alpha:
      specifier: 1.0.0
      version: 1.0.0
    beta:
      specifier: 2.0.0
      version: 2.0.0

overrides:
  zeta: 1.0.0
  gamma: 2.0.0

importers:

  .:
    dependencies:
      alpha:
        specifier: 'catalog:'
        version: 1.0.0

packages:

  alpha@1.0.0:
    resolution: {integrity: sha512-alpha}
    engines: {node: '>=18'}

snapshots:

  alpha@1.0.0: {}
";
    let lock = Lockfile::parse(valid).unwrap();
    lock.validate(ValidateOptions {
        no_orphans: true,
        canonical: true,
    })
    .unwrap();
    assert_eq!(
        lock.to_yaml(FormatOptions { canonical: true }).unwrap(),
        valid
    );

    // Out-of-order top-level keys (packages before importers).
    let bad_root = "\
lockfileVersion: '9.0'

packages:

  alpha@1.0.0:
    resolution: {integrity: sha512-alpha}

importers:

  .: {}

snapshots:

  alpha@1.0.0: {}
";
    let Err(LockfileError::InvalidGraph(issues)) =
        Lockfile::parse(bad_root)
            .unwrap()
            .validate(ValidateOptions {
                no_orphans: false,
                canonical: true,
            })
    else {
        panic!("expected canonical order error for top-level keys");
    };
    assert!(issues.iter().any(|i| i.path.is_empty()));

    // Out-of-order fields inside a packages entry (engines before resolution).
    let bad_record = "\
lockfileVersion: '9.0'

importers:

  .: {}

packages:

  alpha@1.0.0:
    engines: {node: '>=18'}
    resolution: {integrity: sha512-alpha}

snapshots:

  alpha@1.0.0: {}
";
    let Err(LockfileError::InvalidGraph(issues)) =
        Lockfile::parse(bad_record)
            .unwrap()
            .validate(ValidateOptions {
                no_orphans: false,
                canonical: true,
            })
    else {
        panic!("expected canonical order error for package fields");
    };
    assert!(issues.iter().any(|i| i.path == ["packages", "alpha@1.0.0"]));

    // Non-canonical CRLF line endings.
    let crlf = valid.replace('\n', "\r\n");
    let Err(LockfileError::InvalidGraph(issues)) =
        Lockfile::parse(&crlf).unwrap().validate(ValidateOptions {
            no_orphans: false,
            canonical: true,
        })
    else {
        panic!("expected canonical error for CRLF");
    };
    assert!(issues.iter().any(|i| i.message.contains("LF")));

    // Non-canonical formatting (double quotes / flow importers / comment) fails validate --canonical,
    // and canonical rendering fixes it while preserving overrides order.
    let messy = "\
# comment
lockfileVersion: \"9.0\"
overrides:
  zeta: 1.0.0
  alpha: 2.0.0
importers: {.: {}}
";
    let messy_lock = Lockfile::parse(messy).unwrap();
    assert!(
        messy_lock
            .validate(ValidateOptions {
                no_orphans: false,
                canonical: true,
            })
            .is_err()
    );
    // Default to_yaml still returns exact input bytes.
    assert_eq!(messy_lock.to_yaml(FormatOptions::default()).unwrap(), messy);

    // Canonical merge output preserves overrides order and passes validate --canonical.
    let merged = merge(&messy_lock, &messy_lock, &messy_lock, None).unwrap();
    let canonical_out = merged.to_yaml(FormatOptions { canonical: true }).unwrap();
    let reparsed = Lockfile::parse(&canonical_out).unwrap();
    reparsed
        .validate(ValidateOptions {
            no_orphans: true,
            canonical: true,
        })
        .unwrap();
    let override_keys: Vec<_> = reparsed.project().unwrap()["overrides"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(override_keys, ["zeta", "alpha"]);
}
